//! `gaia.source.download`: a URL fetched and checked against its digest.

use daedalus::prelude::*;
use gaia_step::{Ctx, ErrorKind, KeyBuilder, Step, StepError, Store, Tool};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind};
use std::fs;
use std::path::{Path, PathBuf};

const NAME: &str = "gaia.source.download";

/// curl's exit when the server will not resume.
const CANNOT_RESUME: i32 = 33;

/// Where partial downloads wait to be resumed: `downloads` next to the
/// store's root.
pub fn partial_dir(store: &Store) -> PathBuf {
    store.root().with_file_name("downloads")
}

/// Fetches `url` with the `curl` program given and checks it against
/// `digest` (`sha256:<hex>`, from the lock). `kind` is the artifact kind
/// the description gives it (`archive`, `firmware`). `mirrors`, when given,
/// one URL a line, are tried in order after `url` fails: the digest decides, so a mirror
/// cannot change what is fetched, and one dead host does not stop a build.
/// Neither is in the key: the file is its digest.
#[node(
    id = "gaia.source.download",
    inputs(store, curl, url, digest, kind, mirrors),
    outputs(file)
)]
pub fn source_download(
    store: &str,
    curl: &str,
    url: &str,
    digest: &str,
    kind: &str,
    mirrors: Option<&String>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let want = Digest::parse(digest.trim()).ok_or_else(|| {
        StepError::body(NAME, format!("{url}: `{digest}` is not a sha256 digest"))
    })?;
    let key = KeyBuilder::new(NAME, 1).input("file", want).finish();
    let partials = partial_dir(&store);
    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[("file", Path::new("file"))],
        |work| {
            fs::create_dir_all(&partials).map_err(|e| StepError::body(NAME, e))?;
            let partial = partials.join(format!("{}.part", want.hex()));
            // One fetch of a digest at a time: they would write one file.
            let lock = fs::File::create(partials.join(format!("{}.lock", want.hex())))
                .map_err(|e| StepError::body(NAME, e))?;
            lock.lock().map_err(|e| StepError::body(NAME, e))?;
            let fetch = |url: &str, resume: bool| {
                let mut tool =
                    Tool::new(curl).args(["--location", "--fail", "--silent", "--show-error"]);
                if resume {
                    tool = tool.args(["--continue-at", "-"]);
                }
                tool.arg("--output")
                    .arg(&partial)
                    .arg(url)
                    .env("PATH", "/usr/bin:/bin")
            };
            let mirrors = mirrors.map(|text| text.lines().map(str::trim).filter(|l| !l.is_empty()));
            let places = std::iter::once(url).chain(mirrors.into_iter().flatten());
            let mut failed: Vec<StepError> = Vec::new();
            for (n, url) in places.enumerate() {
                // A partial file is resumed from its own place only.
                if n > 0 && partial.exists() {
                    fs::remove_file(&partial).map_err(|e| StepError::body(NAME, e))?;
                }
                let fetched = match work.run(&fetch(url, n == 0)) {
                    Ok(_) => Ok(()),
                    Err(error) if *error.kind() == ErrorKind::Exit(CANNOT_RESUME) => {
                        // The server will not resume: start again from nothing.
                        fs::remove_file(&partial).map_err(|e| StepError::body(NAME, e))?;
                        work.run(&fetch(url, false))
                            .map(|_| ())
                            .map_err(|e| named(url, e))
                    }
                    Err(error) => Err(named(url, error)),
                };
                if let Err(error) = fetched {
                    failed.push(error);
                    continue;
                }
                let got = file_digest(&partial).map_err(|e| StepError::body(NAME, e))?;
                if got == want {
                    failed.clear();
                    break;
                }
                let _ = fs::remove_file(&partial);
                failed.push(StepError::body(
                    NAME,
                    format!("{url}: digest mismatch: the lock says {want}, the download is {got}"),
                ));
            }
            match failed.len() {
                0 => {}
                1 => return Err(failed.remove(0)),
                _ => {
                    let reasons: Vec<String> = failed
                        .iter()
                        .map(|e| e.to_string().lines().next().unwrap_or_default().to_string())
                        .collect();
                    let mut error = StepError::body(
                        NAME,
                        format!("every place failed:\n  {}", reasons.join("\n  ")),
                    );
                    if let Some(log) = failed.iter().rev().find_map(|e| e.log()) {
                        error = error.with_log(log.to_path_buf());
                    }
                    return Err(error);
                }
            }
            // The partial file is beside the store, and the store may be a
            // file system of its own (a subvolume): then it is copied over.
            let file = work.dir().join("file");
            match fs::rename(&partial, &file) {
                Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                    gaia_store::copy_file(&partial, &file).and_then(|_| fs::remove_file(&partial))
                }
                done => done,
            }
            .map_err(|e| StepError::body(NAME, e))
        },
    )?;
    Ok(Artifact {
        kind: ArtifactKind::parse(kind),
        object: made.outputs["file"].into(),
    })
}

/// A failed fetch, with the URL in its reason.
fn named(url: &str, error: StepError) -> StepError {
    let text = error.to_string();
    let first = text.lines().next().unwrap_or_default();
    let what = first.strip_prefix(&format!("{NAME}: ")).unwrap_or(first);
    let mut named = StepError::body(NAME, format!("{url}: {what}"));
    if let Some(log) = error.log() {
        named = named.with_log(log.to_path_buf());
    }
    named
}
