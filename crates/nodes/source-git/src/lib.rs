//! Node `gaia.source.git`: a git commit, as a stored tree of its checkout.
//!
//! Inputs: the store, the `git` program (pinned by path), the repository
//! URL, the commit the lock resolved and an optional `subdir`. Output: a
//! [`Tree`] of the checkout without `.git`, or of the `subdir` directory of
//! it.
//!
//! - **Key:** the commit, and the `subdir` when one is set. The same commit
//!   from any URL or mirror is the same tree.
//! - **Subdir:** a directory of the commit, as its own tree: its names at
//!   the top of the output, nothing above it. A `subdir` that is not a
//!   directory at that commit fails, naming the commit and the top level's
//!   names.
//! - **Shared object cache:** objects are fetched into one bare repository
//!   per URL in `git/` next to the store, shared by every product that uses
//!   the store. A commit already there is not fetched again.
//! - **Exactly the commit:** a shallow fetch of that one commit, no tags,
//!   no refs written.
//! - **Local clones first:** `local` lists repositories on this machine
//!   (one path per line) that may hold the commit; each is asked before the
//!   URL, which may itself be a path. They are not in the key: the commit
//!   is the same wherever it is fetched from. A commit none of them has
//!   fails, naming the commit and every place asked, with what each said.
//! - **Submodules are declared, never implicit:** a submodule's path is
//!   left empty, as git leaves it before `submodule update`. A submodule is
//!   its own source in a description, checked out by its own node and put
//!   in place by a file tree step.
//! - **Objects:** [`objects`] (`gaia.source.git-objects`) gives the
//!   commit with its history instead, as a bare repository with one ref,
//!   for a build that fetches the commit itself.
//! - **Modes:** files are `0644`, or `0755` when git marks them executable;
//!   directories `0755`. The tree's digest does not depend on the umask.

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store, Tool, Work};
use gaia_types::Tree;
use sha2::{Digest as _, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The node's id, and the step name in its errors and logs.
pub const NAME: &str = "gaia.source.git";
/// The work directory this step expects when no earlier run recorded its
/// size. In RAM when there is room (see `gaia_step::Step::ram_work`): a tree
/// of many small files is written once to the store's disk, not written,
/// read back and renamed there.
const WORK_BYTES: u64 = 2 << 30;

/// The shared object cache for `store`: `git` next to its root.
pub fn cache_dir(store: &Store) -> PathBuf {
    store.root().with_file_name("git")
}

/// The bare repository in `cache` that holds `url`'s objects.
pub fn cache_repository(cache: &Path, url: &str) -> PathBuf {
    let digest = Sha256::digest(url.as_bytes());
    let hex: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    cache.join(format!("{hex}.git"))
}

/// Checks out `commit` of `url` into the store, or its `subdir` directory.
#[node(
    id = "gaia.source.git",
    inputs(store, git, url, commit, subdir, local),
    outputs(tree)
)]
pub fn source(
    store: &str,
    git: &str,
    url: &str,
    commit: &str,
    subdir: Option<&String>,
    local: Option<&String>,
    cx: &Ctx,
) -> Result<Tree, StepError> {
    let local: Vec<&str> = local
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let commit = commit.trim();
    if !is_commit(commit) {
        return Err(StepError::body(
            NAME,
            format!("{url}: `{commit}` is not a full commit id; the lock gives one"),
        ));
    }
    let subdir = match subdir {
        Some(text) => {
            Some(check_subdir(text).map_err(|why| StepError::body(NAME, format!("{url}: {why}")))?)
        }
        None => None,
    };
    let mut key = KeyBuilder::new(NAME, 1).config("commit", commit);
    if let Some(subdir) = &subdir {
        key = key.config("subdir", subdir);
    }
    let key = key.finish();
    let cache = cache_repository(&cache_dir(&store), url);
    let made = Step::new(&store, cx, NAME, key)
        .ram_work(WORK_BYTES)
        .look_up_or_make(
        &[("tree", Path::new("tree"))],
        |work| {
            fetch(work, git, url, &local, commit, &cache, true)?;
            // What the tree is read from: the commit's root, or a directory of
            // it. Checked here, where the commit is in the cache.
            let from = match &subdir {
                None => commit.to_string(),
                Some(subdir) => {
                    let at = format!("{commit}:{subdir}");
                    match query(git, &cache, &["cat-file", "-t", &at]).as_deref() {
                        Some("tree\n") => at,
                        Some(_) => {
                            return Err(StepError::body(
                                NAME,
                                format!("{url}: `{subdir}` at commit {commit} is a file, not a directory"),
                            ));
                        }
                        None => {
                            let mut names: Vec<String> =
                                query(git, &cache, &["ls-tree", "--name-only", commit])
                                    .unwrap_or_default()
                                    .lines()
                                    .map(str::to_string)
                                    .collect();
                            names.sort();
                            return Err(StepError::body(
                                NAME,
                                format!(
                                    "{url}: no directory `{subdir}` at commit {commit}; its top level holds: {}",
                                    if names.is_empty() { "nothing".to_string() } else { names.join(", ") }
                                ),
                            ));
                        }
                    }
                }
            };
            let tree = work.dir().join("tree");
            fs::create_dir(&tree).map_err(|e| StepError::body(NAME, e))?;
            let index = work.dir().join("index");
            let in_cache = |args: &[&str]| {
                git_tool(git)
                    .arg("--git-dir")
                    .arg(&cache)
                    .arg("--work-tree")
                    .arg(&tree)
                    .args(args)
                    .env("PATH", "/usr/bin:/bin")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_INDEX_FILE", &index)
            };
            // This step's own index, so steps sharing the cache never share one.
            work.run(&in_cache(&["read-tree", &from]))?;
            work.run(&in_cache(&["checkout-index", "--all", "--force"]))?;
            fs::remove_file(&index).map_err(|e| StepError::body(NAME, e))?;
            normalize_modes(&tree).map_err(|e| StepError::body(NAME, e))
        },
    )?;
    Ok(Tree {
        object: made.outputs["tree"].into(),
        entries: Vec::new(),
    })
}

/// Fetches `commit` into the cache, unless it is there: from each of
/// `local` in turn, then from `url`.
fn fetch(
    work: &mut Work<'_>,
    git: &str,
    url: &str,
    local: &[&str],
    commit: &str,
    cache: &Path,
    shallow: bool,
) -> Result<(), StepError> {
    fs::create_dir_all(cache).map_err(|e| StepError::body(NAME, e))?;
    // One fetch into a cache repository at a time: git's shallow file takes
    // one writer.
    let lock =
        fs::File::create(cache.with_extension("lock")).map_err(|e| StepError::body(NAME, e))?;
    lock.lock().map_err(|e| StepError::body(NAME, e))?;
    let git_in = |args: &[&str]| {
        git_tool(git)
            .arg("--git-dir")
            .arg(cache)
            .args(args)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", work_home(cache))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
    };
    if !cache.join("HEAD").exists() {
        work.run(&git_in(&["init", "--quiet", "--bare"]))?;
    }
    if work
        .run(&git_in(&[
            "cat-file",
            "-e",
            &format!("{commit}^{{commit}}"),
        ]))
        .is_ok()
    {
        return Ok(());
    }
    // A fetch that is killed (a cancelled run, a fail-fast sibling) leaves
    // git's lock files behind, and every later fetch into the cache fails on
    // them. Those it made are removed when it fails; a lock that was there
    // before it started is not its own, and is left.
    let mut tried = Vec::new();
    let mut last_log = None;
    for from in local.iter().copied().chain([url]) {
        let before = git_locks(cache);
        let mut args = vec![
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
        ];
        if shallow {
            args.extend(["--depth", "1"]);
        }
        args.extend([from, commit]);
        let fetched = work.run(&git_in(&args));
        match fetched {
            Err(error) => {
                for lock in git_locks(cache).difference(&before) {
                    let _ = fs::remove_file(lock);
                }
                let tail = error.stderr_tail().join(" ");
                tried.push(format!("{from}: {}", tail.trim()));
                last_log = error.log().map(Path::to_path_buf);
            }
            // A shallow fetch of a commit that is not the one asked for (a
            // remote that ignored the want) is not accepted.
            Ok(_) => {
                let there = work
                    .run(&git_in(&[
                        "cat-file",
                        "-e",
                        &format!("{commit}^{{commit}}"),
                    ]))
                    .is_ok();
                if there {
                    return Ok(());
                }
                tried.push(if shallow {
                    format!("{from}: the fetch did not bring the commit")
                } else {
                    format!("{from}: the fetch did not bring the commit with its history (a shallow clone has no history to give)")
                });
            }
        }
    }
    let mut why = StepError::body(
        NAME,
        if tried.len() == 1 {
            format!(
                "{url}: cannot fetch commit {commit}: {}",
                tried[0].split_once(": ").map_or("", |(_, why)| why)
            )
        } else {
            format!(
                "{url}: cannot fetch commit {commit} from any of the {} places asked:\n  {}",
                tried.len(),
                tried.join("\n  ")
            )
        },
    );
    if let Some(log) = last_log {
        why = why.with_log(log);
    }
    Err(why)
}

/// git's lock files in a cache repository: at its top (`shallow.lock`,
/// `packed-refs.lock`, `config.lock`) and under `refs/`.
fn git_locks(cache: &Path) -> std::collections::BTreeSet<PathBuf> {
    fn walk(dir: &Path, deep: bool, found: &mut std::collections::BTreeSet<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if is_dir && deep {
                walk(&path, true, found);
            } else if !is_dir && path.extension().is_some_and(|ext| ext == "lock") {
                found.insert(path);
            }
        }
    }
    let mut found = std::collections::BTreeSet::new();
    walk(cache, false, &mut found);
    walk(&cache.join("refs"), true, &mut found);
    found
}

/// The shared cache of whole histories for `url`, next to its shallow one:
/// a repository only ever fetched in full, so a commit in it has
/// everything reachable from it.
pub fn full_cache_repository(cache: &Path, url: &str) -> PathBuf {
    cache_repository(cache, url).with_extension("full.git")
}

/// The ref the objects repository has, the only one: the locked commit.
pub const LOCKED_REF: &str = "refs/heads/locked";

/// A bare repository of `commit` of `url` and everything reachable from it,
/// for a build that fetches the commit itself (Cargo's git dependencies).
///
/// - **Key:** the commit alone. The repository is made fresh from the
///   shared cache of whole histories, not that cache itself: its content
///   follows from the commit, whatever else the cache holds.
/// - **One ref:** `refs/heads/locked`, which `HEAD` names, at the commit.
///   No tags, no other refs, no objects the commit does not reach. The
///   commit can be fetched by its id or by the ref.
/// - **Local clones first**, as for the checkout. A shallow clone has no
///   history to give, and is passed over.
#[node(
    id = "gaia.source.git-objects",
    inputs(store, git, url, commit, local),
    outputs(repo)
)]
pub fn objects(
    store: &str,
    git: &str,
    url: &str,
    commit: &str,
    local: Option<&String>,
    cx: &Ctx,
) -> Result<Tree, StepError> {
    let local: Vec<&str> = local
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let store = Store::open(store).map_err(StepError::store(OBJECTS))?;
    let commit = commit.trim();
    if !is_commit(commit) {
        return Err(StepError::body(
            OBJECTS,
            format!("{url}: `{commit}` is not a full commit id; the lock gives one"),
        ));
    }
    let key = KeyBuilder::new(OBJECTS, 1)
        .config("commit", commit)
        .finish();
    let full = full_cache_repository(&cache_dir(&store), url);
    let made = Step::new(&store, cx, OBJECTS, key).look_up_or_make(
        &[("repo", Path::new("repo"))],
        |work| {
            fetch(work, git, url, &local, commit, &full, false)?;
            let repo = work.dir().join("repo");
            let format = if commit.len() == 64 { "sha256" } else { "sha1" };
            let plain = |tool: Tool| {
                tool.env("PATH", "/usr/bin:/bin")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_TERMINAL_PROMPT", "0")
            };
            // No template: no hooks, no description, nothing but a repository.
            work.run(&plain(
                git_tool(git)
                    // Loose refs, a file each, whatever git's own default.
                    .args(["-c", "init.defaultRefFormat=files"])
                    .args(["init", "--quiet", "--bare", "--template="])
                    .arg(format!("--object-format={format}"))
                    .arg("--initial-branch=locked")
                    .arg(&repo),
            ))?;
            // The commit's closure, one pack, made on one thread so the same
            // commit gives the same pack.
            work.run(&plain(
                git_tool(git)
                    .arg("--git-dir")
                    .arg(&repo)
                    .args([
                        "-c",
                        "pack.threads=1",
                        "-c",
                        "transfer.unpackLimit=1",
                        "fetch",
                        "--quiet",
                        "--no-tags",
                        "--no-write-fetch-head",
                        "--no-recurse-submodules",
                    ])
                    .arg(&full)
                    .arg(format!("{commit}:{LOCKED_REF}"))
                    .env("HOME", work_home(&full)),
            ))?;
            normalize_modes(&repo).map_err(|e| StepError::body(OBJECTS, e))
        },
    )?;
    Ok(Tree {
        object: made.outputs["repo"].into(),
        entries: Vec::new(),
    })
}

/// The objects node's id.
pub const OBJECTS: &str = "gaia.source.git-objects";

/// What every git this node runs is given first: no automatic
/// maintenance or gc, in the foreground or detached. After a fetch, git
/// runs `git maintenance run --auto --detach`, which outlives the fetch
/// and takes `objects/maintenance.lock` (and may write commit-graphs or
/// repack) in the repository while the store reads it, or while another
/// step fetches from a cache. With these, a step's git leaves no process
/// behind, and what it stores is what it fetched. Given as `-c`, they win
/// over any git configuration the environment carries.
const NO_BACKGROUND: [&str; 8] = [
    "-c",
    "maintenance.auto=false",
    "-c",
    "maintenance.autoDetach=false",
    "-c",
    "gc.auto=0",
    "-c",
    "gc.autoDetach=false",
];

/// `git` with [`NO_BACKGROUND`].
fn git_tool(git: &str) -> Tool {
    Tool::new(git).args(NO_BACKGROUND)
}

/// A read-only git query on the cache: its stdout, or `None` when git fails.
fn query(git: &str, cache: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(git)
        .args(NO_BACKGROUND)
        .arg("--git-dir")
        .arg(cache)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A `subdir` in normal names only, joined by `/`: what the description
/// checks too, here for a node run on its own.
fn check_subdir(text: &str) -> Result<String, String> {
    use std::path::Component;
    if text.is_empty() {
        return Err("an empty subdir".into());
    }
    let mut names = Vec::new();
    for part in Path::new(text).components() {
        match part {
            Component::Normal(name) => names.push(name.to_string_lossy().into_owned()),
            _ => return Err(format!("subdir `{text}` is not a plain relative path")),
        }
    }
    Ok(names.join("/"))
}

/// Git wants a home; the cache's parent is one nothing else reads.
fn work_home(cache: &Path) -> PathBuf {
    cache.parent().unwrap_or(cache).to_path_buf()
}

/// A full SHA-1 or SHA-256 commit id.
fn is_commit(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Files 0644 or 0755 (any execute bit), directories 0755.
fn normalize_modes(dir: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            normalize_modes(&path)?;
        } else {
            let mode = entry.metadata()?.permissions().mode();
            let mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

/// The node, for a registry.
pub const NODES: [&NodeRecord; 2] = [&SOURCE_NODE, &OBJECTS_NODE];
