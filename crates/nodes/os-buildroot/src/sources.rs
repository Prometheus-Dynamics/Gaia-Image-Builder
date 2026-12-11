//! `gaia.os.buildroot.sources`: every file Buildroot would download for a
//! config, with each http(s) place it gives and the sha256 of its own
//! `.hash` lines.
//!
//! The step configures Buildroot as the host plan does and asks it: `make
//! show-info` gives each package's download directory, files and URIs, and
//! `make printvars` its hash files (`<PKG>_HASH_FILES`, Buildroot's own
//! list, the global patch directories' included). A file is listed once
//! under `<dl dir>/<file>`, with the places of every package that names it,
//! upstream first. A file no `.hash` line names has no sha256 here: `gaia
//! lock` fetches it once and records what it got.
//!
//! Its output, `sources.json`, is what `gaia lock` records for the image
//! (`<image>.os.downloads`), and what the build checks the lock against: a
//! config that needs a file the lock lacks fails before Buildroot runs.
//! Keyed on the whole config, as the host plan is.

use crate::{
    BuildrootHost, OsConfig, Prepared, admit, configure, host::captured, make_tool, prepare_plan,
};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, Step, StepError, Store, Work};
use gaia_types::Tree;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const NAME: &str = "gaia.os.buildroot.sources";
const KEY_VERSION: u32 = 2;
const FILE: &str = "sources.json";

/// One file Buildroot downloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    /// Under the download directory: `<dl dir>/<file>`.
    pub path: String,
    /// Each http(s) place, upstream first, then the mirrors Buildroot adds.
    pub urls: Vec<String>,
    /// `sha256:<hex>` from a `.hash` line, when one names the file.
    pub sha256: Option<String>,
    /// The packages that name it.
    pub packages: Vec<String>,
}

/// The config's downloads: a tree of `sources.json`.
#[node(
    id = "gaia.os.buildroot.sources",
    inputs(store, source, os, inputs, host, root),
    outputs(sources)
)]
pub fn os_buildroot_sources(
    store: &str,
    source: Tree,
    os: &OsConfig,
    inputs: FanIn<'_, Tree>,
    host: &BuildrootHost,
    root: Option<&Tree>,
    cx: &Ctx,
) -> Result<Tree, StepError> {
    let host = &crate::in_root(NAME, store, host, root)?;
    let inputs: Vec<Tree> = inputs.iter().map(|tree| (*tree).clone()).collect();
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |why: String| StepError::body(NAME, why);
    let mut prepared = prepare_plan(&store, &source, os, &inputs, host).map_err(fail)?;
    let mode = crate::patches::mode_of(host).map_err(fail)?;
    crate::patches::apply_to(&store, cx, &mut prepared, mode)?;
    let key = prepared.key(NAME, KEY_VERSION, os, host).finish();
    let made = Step::new(&store, cx, NAME, key)
        .look_up_or_make(&[("sources", Path::new(FILE))], |work| {
            list(work, &prepared, os, host)
        })?;
    let scratch = store.scratch().map_err(StepError::store(NAME))?;
    let dir = scratch.path().join("sources");
    fs::create_dir(&dir).map_err(|e| fail(e.to_string()))?;
    gaia_store::copy_file(store.path(&made.outputs["sources"]), dir.join(FILE))
        .map_err(|e| fail(format!("{FILE}: {e}")))?;
    let object = store.put_tree(&dir).map_err(StepError::store(NAME))?;
    Ok(Tree {
        object: object.into(),
        entries: Vec::new(),
    })
}

fn list(
    work: &mut Work<'_>,
    prepared: &Prepared,
    os: &OsConfig,
    host: &BuildrootHost,
) -> Result<(), StepError> {
    let fail = |why: String| StepError::body(NAME, why);
    let slot = admit(NAME, host, &|| work.cancelled(), false, "download list")?;
    let dir = work.dir().to_path_buf();
    let out = dir.join("out");
    fs::create_dir(&out).map_err(|e| fail(format!("output directory: {e}")))?;
    configure(NAME, work, prepared, &out, host, &slot)?;
    let (src, vars) = (&prepared.src, &prepared.vars);
    let info = captured(
        work,
        make_tool(host, src, &out, vars, &["show-info"], &slot),
    )?;
    let hashes = captured(
        work,
        make_tool(host, src, &out, vars, &["printvars"], &slot)
            .arg("VARS=%_HASH_FILES")
            .arg("PARALLEL_JOBS=1"),
    )?;
    let read = |path: &Path| fs::read_to_string(src.join(path)).ok();
    let overridden: Vec<&str> = os.overrides.iter().map(|o| o.package.as_str()).collect();
    let listed = downloads(&info, &hashes, &overridden, &read).map_err(fail)?;
    let text = serde_json::to_string_pretty(&listed).map_err(|e| fail(e.to_string()))?;
    fs::write(dir.join(FILE), format!("{text}\n")).map_err(|e| fail(format!("{FILE}: {e}")))?;
    fs::remove_dir_all(&out).map_err(|e| fail(format!("output directory: {e}")))
}

/// Every download of `show_info` (Buildroot's `show-info`), each file once,
/// with the sha256 the hash files of `hash_vars` (`printvars` of
/// `%_HASH_FILES`) give it, read with `read`. Sorted by path. A package
/// built from an input tree (`overridden`, in make's form: `LINUX`)
/// downloads nothing, though `show-info` still names its file.
pub fn downloads(
    show_info: &str,
    hash_vars: &str,
    overridden: &[&str],
    read: &dyn Fn(&Path) -> Option<String>,
) -> Result<Vec<Listed>, String> {
    let info: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(show_info).map_err(|e| format!("Buildroot's show-info: {e}"))?;
    let hash_files: BTreeMap<&str, Vec<&str>> = hash_vars
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(name, value)| {
            Some((
                name.trim().strip_suffix("_HASH_FILES")?,
                value.split_whitespace().collect(),
            ))
        })
        .collect();
    let mut files: BTreeMap<String, Listed> = BTreeMap::new();
    for (package, entry) in &info {
        let Some(dl_dir) = entry["dl_dir"].as_str().filter(|d| !d.is_empty()) else {
            continue;
        };
        let var = package.to_uppercase().replace(['-', '.'], "_");
        if overridden.contains(&var.as_str()) {
            continue;
        }
        let sums = hash_files
            .get(var.as_str())
            .map(|paths| sums(paths, read))
            .unwrap_or_default();
        for download in entry["downloads"].as_array().into_iter().flatten() {
            let Some(source) = download["source"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            if source.contains('/') {
                return Err(format!("{package}: download {source:?} is not a file name"));
            }
            let urls: Vec<String> = download["uris"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|uri| http_url(uri.as_str()?, source))
                .collect();
            let path = format!("{dl_dir}/{source}");
            let sha256 = sums.get(source).cloned();
            let listed = files.entry(path.clone()).or_insert_with(|| Listed {
                path: path.clone(),
                urls: Vec::new(),
                sha256: None,
                packages: Vec::new(),
            });
            for url in urls {
                if !listed.urls.contains(&url) {
                    listed.urls.push(url);
                }
            }
            match (&listed.sha256, sha256) {
                (Some(had), Some(new)) if *had != new => {
                    return Err(format!(
                        "{path}: the hash files give two sha256s, {had} and {new}"
                    ));
                }
                (None, Some(new)) => listed.sha256 = Some(new),
                _ => {}
            }
            listed.packages.push(package.clone());
        }
    }
    for listed in files.values() {
        if listed.urls.is_empty() {
            return Err(format!(
                "{} ({}): Buildroot gives no http(s) place for it, so it cannot be locked",
                listed.path,
                listed.packages.join(", ")
            ));
        }
    }
    Ok(files.into_values().collect())
}

/// The `sha256` lines of the hash files, file name to `sha256:<hex>`.
fn sums(paths: &[&str], read: &dyn Fn(&Path) -> Option<String>) -> BTreeMap<String, String> {
    let mut sums = BTreeMap::new();
    for path in paths {
        let Some(text) = read(Path::new(path)) else {
            continue;
        };
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if let (Some("sha256"), Some(hex), Some(file)) =
                (words.next(), words.next(), words.next())
                && hex.len() == 64
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                sums.entry(file.to_string())
                    .or_insert_with(|| format!("sha256:{}", hex.to_ascii_lowercase()));
            }
        }
    }
    sums
}

/// The place of `source` that a Buildroot URI names, when its method is
/// http or https: `https+https://site/dir` is `https://site/dir/<source>`,
/// and `https|urlencode+…` has the file name percent-encoded.
fn http_url(uri: &str, source: &str) -> Option<String> {
    let (method, site) = uri.split_once('+')?;
    let (method, options) = method.split_once('|').unwrap_or((method, ""));
    if !matches!(method, "http" | "https") {
        return None;
    }
    if !(site.starts_with("http://") || site.starts_with("https://")) {
        return None;
    }
    let name = if options.split('|').any(|o| o == "urlencode") {
        source
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    } else {
        source.to_string()
    };
    Some(format!("{}/{name}", site.trim_end_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = r#"{
      "busybox": {"type": "target", "dl_dir": "busybox", "downloads": [
        {"source": "busybox-1.38.0.tar.bz2", "uris": [
          "https+https://www.busybox.net/downloads",
          "https|urlencode+https://sources.buildroot.net/busybox",
          "https|urlencode+https://sources.buildroot.net"]}]},
      "host-gcc-final": {"type": "host", "dl_dir": "gcc", "downloads": [
        {"source": "gcc-15.3.0.tar.xz", "uris": ["https+https://ftpmirror.gnu.org/gcc/gcc-15.3.0"]}]},
      "host-gcc-initial": {"type": "host", "dl_dir": "gcc", "downloads": [
        {"source": "gcc-15.3.0.tar.xz", "uris": ["https+https://ftpmirror.gnu.org/gcc/gcc-15.3.0",
          "https|urlencode+https://sources.buildroot.net/gcc"]}]},
      "libfoo": {"type": "target", "dl_dir": "libfoo", "downloads": [
        {"source": "libfoo-1+x.tar.gz", "uris": ["git+https://example.org/foo.git",
          "https|urlencode+https://sources.buildroot.net/libfoo"]}]},
      "skeleton": {"type": "target", "dl_dir": "", "downloads": []}
    }"#;

    #[test]
    fn each_file_once_with_its_places_and_hash() {
        let vars = "BUSYBOX_HASH_FILES=/br/package/busybox/busybox.hash\nHOST_GCC_FINAL_HASH_FILES=/br/package/gcc/15.3.0/gcc.hash\nHOST_GCC_INITIAL_HASH_FILES=/br/package/gcc/15.3.0/gcc.hash\n";
        let read = |path: &Path| -> Option<String> {
            match path.to_str()? {
                "/br/package/busybox/busybox.hash" => Some(format!(
                    "# From upstream\nsha256  {}  busybox-1.38.0.tar.bz2\nsha256  {}  LICENSE\n",
                    "A".repeat(64),
                    "b".repeat(64)
                )),
                "/br/package/gcc/15.3.0/gcc.hash" => {
                    Some(format!("sha512 {} gcc-15.3.0.tar.xz\n", "c".repeat(128)))
                }
                _ => None,
            }
        };
        let got = downloads(INFO, vars, &[], &read).expect("listed");
        let paths: Vec<&str> = got.iter().map(|l| l.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "busybox/busybox-1.38.0.tar.bz2",
                "gcc/gcc-15.3.0.tar.xz",
                "libfoo/libfoo-1+x.tar.gz"
            ]
        );
        assert_eq!(got[0].sha256, Some(format!("sha256:{}", "a".repeat(64))));
        assert_eq!(
            got[0].urls,
            [
                "https://www.busybox.net/downloads/busybox-1.38.0.tar.bz2",
                "https://sources.buildroot.net/busybox/busybox-1.38.0.tar.bz2",
                "https://sources.buildroot.net/busybox-1.38.0.tar.bz2"
            ]
        );
        // Only a sha512 line: no sha256, so `gaia lock` hashes it.
        assert_eq!(got[1].sha256, None);
        assert_eq!(got[1].packages, ["host-gcc-final", "host-gcc-initial"]);
        assert_eq!(got[1].urls.len(), 2, "the places of both, once each");
        // A git package: its http place only, the file name encoded.
        assert_eq!(
            got[2].urls,
            ["https://sources.buildroot.net/libfoo/libfoo-1%2Bx.tar.gz"]
        );
    }

    #[test]
    fn a_file_with_no_http_place_is_refused_by_name() {
        let info = r#"{"own": {"dl_dir": "own", "downloads": [
            {"source": "own-1.tar.gz", "uris": ["git+https://example.org/own.git"]}]}}"#;
        let why = downloads(info, "", &[], &|_| None).expect_err("refused");
        assert!(
            why.contains("own/own-1.tar.gz (own)") && why.contains("no http(s) place"),
            "{why}"
        );
        // Built from an input tree: nothing to download.
        assert_eq!(downloads(info, "", &["OWN"], &|_| None), Ok(Vec::new()));
    }
}
