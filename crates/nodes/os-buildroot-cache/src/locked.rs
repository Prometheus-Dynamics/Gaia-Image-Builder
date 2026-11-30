//! `gaia.os.buildroot.locked-downloads`: an image's Buildroot downloads,
//! as `gaia lock` recorded them, checked against what the config needs and
//! put in the download directory.
//!
//! `gaia lock` records each file Buildroot downloads for an image's config
//! (`<image>.os.downloads`): its place under the download directory, its
//! URLs and its digest. The build fetches each one by its digest (a
//! `gaia.source.download` step), and this step takes them all, with the
//! list Buildroot gives for the config as it is now
//! (`gaia.os.buildroot.sources`). A file the list has and the lock does not,
//! or one whose `.hash` line names another sha256 than the lock's, stops the
//! build here, before Buildroot runs, and says to run `gaia lock`. The rest
//! are put in the download directory ([`fill`]), and the Buildroot steps
//! that take this step's output fetch nothing themselves.

use crate::downloads::{LockedFile, fill};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_os_buildroot::Listed;
use gaia_step::{StepError, Store};
use gaia_types::{Artifact, ArtifactKind, BuildrootHost, Tree};
use std::collections::BTreeMap;
use std::path::Path;

const NAME: &str = "gaia.os.buildroot.locked-downloads";

/// Checks the lock's `files` (one `<path> <digest>` a line, in the order
/// of `fetched`) against the list in `sources`, and fills the download
/// directory of `host` with them. `entry` is the lock entry's name, for
/// the error. Gives the list's tree, as the downloads' artifact.
#[node(
    id = "gaia.os.buildroot.locked-downloads",
    inputs(store, sources, host, entry, files, fetched),
    outputs(downloads)
)]
pub fn os_buildroot_locked_downloads(
    store: &str,
    sources: Tree,
    host: &BuildrootHost,
    entry: &str,
    files: &str,
    fetched: FanIn<'_, Artifact>,
) -> Result<Artifact, StepError> {
    let fail = |why: String| StepError::body(NAME, why);
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let object = sources
        .object
        .object_ref()
        .ok_or_else(|| fail("the download list is not in the store".into()))?;
    let text = std::fs::read_to_string(store.path(&object).join("sources.json"))
        .map_err(|e| fail(format!("the download list: {e}")))?;
    let listed: Vec<Listed> =
        serde_json::from_str(&text).map_err(|e| fail(format!("the download list: {e}")))?;
    let locked = parse(files).map_err(fail)?;
    check(&listed, &locked, entry).map_err(fail)?;
    let fetched: Vec<Artifact> = fetched.iter().map(|a| (*a).clone()).collect();
    if fetched.len() != locked.len() {
        return Err(fail(format!(
            "{} files locked and {} fetched",
            locked.len(),
            fetched.len()
        )));
    }
    let files: Vec<LockedFile> = locked
        .into_iter()
        .zip(fetched)
        .map(|((path, digest), artifact)| LockedFile {
            path,
            digest,
            artifact,
        })
        .collect();
    if !Path::new(&host.download_dir).is_absolute() {
        return Err(fail(format!(
            "download directory {:?} is not absolute",
            host.download_dir
        )));
    }
    fill(&store, Path::new(&host.download_dir), &files).map_err(fail)?;
    Ok(Artifact {
        kind: ArtifactKind::parse("buildroot-downloads"),
        object: sources.object,
    })
}

/// The `<path> <digest>` lines, in order.
pub fn parse(files: &str) -> Result<Vec<(String, String)>, String> {
    files
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            line.split_once(' ')
                .map(|(path, digest)| (path.to_string(), digest.trim().to_string()))
                .ok_or_else(|| format!("{line:?} is not `<path> <digest>`"))
        })
        .collect()
}

/// Every file of `listed` is locked, with the sha256 its `.hash` line
/// gives when it has one.
pub fn check(listed: &[Listed], locked: &[(String, String)], entry: &str) -> Result<(), String> {
    let locked: BTreeMap<&str, &str> = locked
        .iter()
        .map(|(path, digest)| (path.as_str(), digest.as_str()))
        .collect();
    let mut missing = Vec::new();
    let mut differ = Vec::new();
    for file in listed {
        match (locked.get(file.path.as_str()), &file.sha256) {
            (None, _) => missing.push(file.path.as_str()),
            (Some(have), Some(want)) if have != want => {
                differ.push(format!(
                    "{} (the lock: {have}, its .hash: {want})",
                    file.path
                ));
            }
            _ => {}
        }
    }
    if missing.is_empty() && differ.is_empty() {
        return Ok(());
    }
    let mut why = format!("the lock's {entry} is not for this config:");
    if !missing.is_empty() {
        why.push_str(&format!("\n  not locked: {}", missing.join(", ")));
    }
    if !differ.is_empty() {
        why.push_str(&format!("\n  another sha256: {}", differ.join(", ")));
    }
    why.push_str(&format!(
        "\nrun `gaia lock --update {entry}`, which asks Buildroot and records what it downloads"
    ));
    Err(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(path: &str, sha256: Option<&str>) -> Listed {
        Listed {
            path: path.into(),
            urls: vec![format!("https://example.org/{path}")],
            sha256: sha256.map(Into::into),
            packages: vec!["p".into()],
        }
    }

    #[test]
    fn a_config_that_needs_more_or_other_files_names_them_and_the_fix() {
        let a = format!("sha256:{}", "a".repeat(64));
        let b = format!("sha256:{}", "b".repeat(64));
        let locked = parse(&format!(
            "x/x-1.tar.gz {a}\ny/y-1.tar.gz {a}\nold/old.tar {a}\n"
        ))
        .expect("parsed");
        let ok = [
            listed("x/x-1.tar.gz", Some(&a)),
            listed("y/y-1.tar.gz", None),
        ];
        check(&ok, &locked, "img.os.downloads").expect("all locked; one extra is fine");
        let bad = [
            listed("x/x-1.tar.gz", Some(&b)),
            listed("z/z-2.tar.xz", None),
        ];
        let why = check(&bad, &locked, "img.os.downloads").expect_err("refused");
        assert!(why.contains("not locked: z/z-2.tar.xz"), "{why}");
        assert!(why.contains("another sha256: x/x-1.tar.gz"), "{why}");
        assert!(why.contains("gaia lock --update img.os.downloads"), "{why}");
    }
}
