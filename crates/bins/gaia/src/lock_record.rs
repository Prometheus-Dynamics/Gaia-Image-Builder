//! `gaia lock` recording what only steps can tell: the lock so far is
//! written beside the lock, and only the steps the entry needs are built
//! (`gaia_graph::Setup::record`), so no `--setting` is needed.
//!
//! - A prefetch (`<component>.prefetch`): the prefetch step with its
//!   sources and root image. Its network is on, its result is taken as it
//!   is, and the digest of the tree it made is what the lock records.
//! - An image's Buildroot downloads (`<image>.os.downloads`): the image's
//!   download list (`<image>.os-sources`), which Buildroot gives with no
//!   network. Each file is recorded with its places and the sha256 of its
//!   `.hash` line; a file no such line names is fetched once here and
//!   recorded with what it hashed to (`first-fetch`), unless the old entry
//!   has it already.

use crate::{args, build, project};
use gaia_lock::{DownloadFile, Entry, Hashed, Want};
use gaia_lock_cmd::Record;

/// The node every prefetch is.
const MAKE: &str = "gaia.build.make";

/// The node of an image's download list.
const SOURCES: &str = "gaia.os.buildroot.sources";

pub fn record(record: &Record<'_>) -> Result<Entry, String> {
    match record.want {
        Want::Fixed { inputs } => Ok(Entry::Fixed {
            inputs: inputs.clone(),
            digest: prefetch(record)?,
        }),
        Want::Downloads { inputs } => downloads(record, inputs),
        _ => Err(format!("{}: not an entry steps record", record.name)),
    }
}

/// The run of the steps `until` for `record`, over the lock so far.
fn run_until(record: &Record<'_>, until: &str) -> Result<crate::record::Run, String> {
    let dir = record
        .product
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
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
        until: Some(until.to_string()),
        record: Some(
            record
                .name
                .strip_suffix(".prefetch")
                .unwrap_or(record.name)
                .to_string(),
        ),
        git_local: record
            .git_local
            .iter()
            .map(|(url, path)| (url.clone(), path.into()))
            .collect(),
        ..Default::default()
    };
    let run = build::build_one(&options);
    let _ = std::fs::remove_file(&partial);
    run.map_err(|stop| format!("running {} to record it: {}", record.name, stop.message))
}

fn prefetch(record: &Record<'_>) -> Result<String, String> {
    if !record.name.ends_with(".prefetch") {
        return Err(format!(
            "{}: a prefetch's lock name ends in `.prefetch`",
            record.name
        ));
    }
    let run = run_until(record, record.name)?;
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

fn downloads(record: &Record<'_>, inputs: &str) -> Result<Entry, String> {
    let name = record.name;
    let image = name
        .strip_suffix(".os.downloads")
        .ok_or_else(|| format!("{name}: an image's downloads are `<image>.os.downloads`"))?;
    let run = run_until(record, &format!("{image}.os-sources"))?;
    let listed = run
        .steps
        .iter()
        .find(|step| step.step == SOURCES)
        .and_then(|step| step.outputs.get("sources"))
        .ok_or_else(|| format!("{name}: the build gave no download list"))?;
    let store =
        gaia_store::Store::open(project::store_dir(record.store).map_err(|stop| stop.message)?)
            .map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(store.path(listed))
        .map_err(|e| format!("{name}: the download list: {e}"))?;
    let listed: Vec<gaia_os_buildroot::Listed> =
        serde_json::from_str(&text).map_err(|e| format!("{name}: the download list: {e}"))?;
    let had: Vec<&DownloadFile> = match record.old {
        Some(Entry::Downloads { files, .. }) => files.iter().collect(),
        _ => Vec::new(),
    };
    let mut files = Vec::new();
    for file in listed {
        let (digest, hashed) = match file.sha256 {
            Some(sha256) => (sha256, Hashed::HashFile),
            None => match had
                .iter()
                .find(|old| old.path == file.path && old.hashed == Hashed::FirstFetch)
            {
                Some(old) => (old.digest.clone(), Hashed::FirstFetch),
                None => (
                    first_fetch(record, &file.path, &file.urls)?,
                    Hashed::FirstFetch,
                ),
            },
        };
        files.push(DownloadFile {
            path: file.path,
            urls: file.urls,
            digest,
            hashed,
        });
    }
    Ok(Entry::Downloads {
        inputs: inputs.to_string(),
        files,
    })
}

/// The digest of a file no `.hash` line names: from the first of its places,
/// in order, that gives it. The build then holds every place to it.
fn first_fetch(record: &Record<'_>, path: &str, urls: &[String]) -> Result<String, String> {
    let mut failed = Vec::new();
    for url in urls {
        match (record.fetch)(url) {
            Ok(digest) => {
                eprintln!(
                    "{}: {path} has no sha256 in Buildroot; hashed it from {url}: {digest}",
                    record.name
                );
                return Ok(digest);
            }
            Err(why) => failed.push(why),
        }
    }
    Err(format!(
        "{path} has no sha256 in Buildroot, and no place gave it to hash:\n  {}",
        failed.join("\n  ")
    ))
}
