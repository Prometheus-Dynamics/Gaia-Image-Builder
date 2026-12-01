//! The git source node against a local bare repository made here.

use gaia_source_git::{cache_dir, source};
use gaia_step::{Ctx, StepError, step_records};
use gaia_store::{Digest, Store, tree_digest};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const GIT: &str = "/usr/bin/git";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(GIT)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@localhost")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@localhost")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout)
        .expect("utf-8")
        .trim()
        .to_string()
}

/// A bare repository with two commits. The first has a file, an executable,
/// a file in a directory, a symlink and a submodule entry.
struct Remote {
    _dir: tempfile::TempDir,
    url: String,
    bare: PathBuf,
    first: String,
    second: String,
}

fn remote() -> Remote {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    std::fs::create_dir_all(work.join("dir")).expect("mkdir");
    git(&work, &["init", "--quiet", "--initial-branch", "main"]);
    std::fs::write(work.join("a.txt"), "a\n").expect("write");
    std::fs::write(work.join("run.sh"), "#!/bin/sh\n").expect("write");
    std::fs::set_permissions(work.join("run.sh"), std::fs::Permissions::from_mode(0o775))
        .expect("chmod");
    std::fs::write(work.join("dir/b.txt"), "b\n").expect("write");
    std::os::unix::fs::symlink("a.txt", work.join("link")).expect("symlink");
    git(&work, &["add", "--all"]);
    // A submodule entry pointing at a commit no one fetches.
    git(
        &work,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,1111111111111111111111111111111111111111,sub",
        ],
    );
    git(&work, &["commit", "--quiet", "--message", "first"]);
    let first = git(&work, &["rev-parse", "HEAD"]);
    std::fs::write(work.join("a.txt"), "a, edited\n").expect("write");
    git(
        &work,
        &["commit", "--quiet", "--all", "--message", "second"],
    );
    let second = git(&work, &["rev-parse", "HEAD"]);
    let bare = dir.path().join("remote.git");
    git(
        dir.path(),
        &["clone", "--quiet", "--bare", "work", "remote.git"],
    );
    Remote {
        url: format!("file://{}", bare.display()),
        bare,
        _dir: dir,
        first,
        second,
    }
}

fn checkout(store: &Path, url: &str, commit: &str) -> Result<(Digest, PathBuf), StepError> {
    checkout_in(store, url, commit, None)
}

fn checkout_in(
    store: &Path,
    url: &str,
    commit: &str,
    subdir: Option<&String>,
) -> Result<(Digest, PathBuf), StepError> {
    checkout_with(GIT, store, url, commit, subdir)
}

fn checkout_from(
    store: &Path,
    url: &str,
    local: &[&Path],
    commit: &str,
) -> Result<(Digest, PathBuf), StepError> {
    let local: Vec<String> = local.iter().map(|p| p.display().to_string()).collect();
    let local = local.join("\n");
    let tree = source(
        &store.display().to_string(),
        GIT,
        url,
        commit,
        None,
        Some(&local),
        &Ctx::new(),
    )?;
    let object = tree.object.object_ref().expect("a tree object");
    let store = Store::open(store).expect("store");
    Ok((object.digest, store.path(&object)))
}

fn checkout_with(
    git: &str,
    store: &Path,
    url: &str,
    commit: &str,
    subdir: Option<&String>,
) -> Result<(Digest, PathBuf), StepError> {
    let tree = source(
        &store.display().to_string(),
        git,
        url,
        commit,
        subdir,
        None,
        &Ctx::new(),
    )?;
    let object = tree.object.object_ref().expect("a tree object");
    let store = Store::open(store).expect("store");
    Ok((object.digest, store.path(&object)))
}

/// A bare repository with a directory `a/b` holding `file`, and a file `top`.
fn nested_remote() -> (tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    std::fs::create_dir_all(work.join("a/b")).expect("mkdir");
    git(&work, &["init", "--quiet", "--initial-branch", "main"]);
    std::fs::write(work.join("a/b/file"), "inside\n").expect("write");
    std::fs::write(work.join("top"), "top\n").expect("write");
    git(&work, &["add", "--all"]);
    git(&work, &["commit", "--quiet", "--message", "nested"]);
    let commit = git(&work, &["rev-parse", "HEAD"]);
    git(
        dir.path(),
        &["clone", "--quiet", "--bare", "work", "remote.git"],
    );
    let url = format!("file://{}", dir.path().join("remote.git").display());
    (dir, url, commit)
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .expect("stat")
        .permissions()
        .mode()
        & 0o7777
}

#[test]
fn a_commit_checks_out_as_its_tree() {
    let remote = remote();
    let root = tempfile::tempdir().expect("tempdir");
    let store = root.path().join("store");
    let (digest, tree) = checkout(&store, &remote.url, &remote.first).expect("checks out");
    println!("first commit {} -> tree {digest}", remote.first);
    let read = |path: &str| std::fs::read_to_string(tree.join(path)).expect("read");
    assert_eq!(read("a.txt"), "a\n");
    assert_eq!(read("dir/b.txt"), "b\n");
    assert_eq!(
        std::fs::read_link(tree.join("link")).expect("link"),
        Path::new("a.txt")
    );
    assert_eq!(mode(&tree.join("a.txt")), 0o644);
    assert_eq!(mode(&tree.join("run.sh")), 0o755);
    assert_eq!(mode(&tree.join("dir")), 0o755);
    assert!(!tree.join(".git").exists());
    // The submodule is not fetched: its path holds nothing.
    let sub: Vec<_> = std::fs::read_dir(tree.join("sub"))
        .into_iter()
        .flatten()
        .collect();
    println!(
        "sub: exists {}, entries {}",
        tree.join("sub").exists(),
        sub.len()
    );
    assert!(sub.is_empty());
    assert_eq!(tree_digest(&tree).expect("digest"), digest);

    // The second commit is another tree.
    let (second, tree) = checkout(&store, &remote.url, &remote.second).expect("checks out");
    println!("second commit {} -> tree {second}", remote.second);
    assert_ne!(second, digest);
    assert_eq!(
        std::fs::read_to_string(tree.join("a.txt")).expect("read"),
        "a, edited\n"
    );
}

#[test]
fn the_same_commit_gives_the_same_digest_twice() {
    let remote = remote();
    let one = tempfile::tempdir().expect("tempdir");
    let two = tempfile::tempdir().expect("tempdir");
    let (a, _) = checkout(&one.path().join("store"), &remote.url, &remote.first).expect("one");
    let (b, _) = checkout(&two.path().join("store"), &remote.url, &remote.first).expect("two");
    println!("two fresh stores: {a} and {b}");
    assert_eq!(a, b);
    // Again in the first store: found, not made.
    let (c, _) = checkout(&one.path().join("store"), &remote.url, &remote.first).expect("again");
    assert_eq!(c, a);
    let store = Store::open(one.path().join("store")).expect("store");
    let made: Vec<bool> = step_records(&gaia_step::logs_dir(&store))
        .iter()
        .map(|record| record.made)
        .collect();
    println!("step record, made: {made:?}");
    assert_eq!(made, [true, false]);
}

#[test]
fn a_commit_in_the_cache_is_not_fetched_again() {
    let remote = remote();
    let root = tempfile::tempdir().expect("tempdir");
    let (a, _) = checkout(&root.path().join("store"), &remote.url, &remote.first).expect("first");
    let store = Store::open(root.path().join("store")).expect("store");
    let cache = cache_dir(&store);
    // A new store beside the same cache, and the remote gone.
    std::fs::remove_dir_all(&remote.bare).expect("rm remote");
    let (b, _) =
        checkout(&root.path().join("store2"), &remote.url, &remote.first).expect("from the cache");
    println!(
        "cache {}: same tree {a} without the remote",
        cache.display()
    );
    assert_eq!(a, b);
}

#[test]
fn a_missing_commit_fails_naming_the_url() {
    let remote = remote();
    let root = tempfile::tempdir().expect("tempdir");
    let missing = "2222222222222222222222222222222222222222";
    let error = checkout(&root.path().join("store"), &remote.url, missing).expect_err("fails");
    println!("missing commit: {error}");
    assert!(error.to_string().contains(&remote.url), "{error}");
    assert!(error.to_string().contains(missing), "{error}");
    // Nothing was stored.
    let store = Store::open(root.path().join("store")).expect("store");
    // A failed body is recorded as failed, and names no output.
    assert!(
        step_records(&gaia_step::logs_dir(&store))
            .iter()
            .all(|r| r.report.failed && r.outputs.is_empty())
    );

    let error = checkout(&root.path().join("store"), &remote.url, "main").expect_err("fails");
    println!("not a commit id: {error}");
    assert!(
        error.to_string().contains("not a full commit id"),
        "{error}"
    );
}

#[test]
fn the_node_registers() {
    let mut registry = daedalus::prelude::Registry::new();
    registry
        .register_all(&gaia_source_git::NODES)
        .expect("registers");
}

#[test]
fn a_subdir_is_the_tree_of_that_directory() {
    let (_dir, url, commit) = nested_remote();
    let root = tempfile::tempdir().expect("tempdir");
    let store = root.path().join("store");
    let sub = "a/b".to_string();
    let (digest, tree) = checkout_in(&store, &url, &commit, Some(&sub)).expect("checks out");
    assert_eq!(
        std::fs::read_to_string(tree.join("file")).expect("read"),
        "inside\n"
    );
    assert!(!tree.join("top").exists(), "the root is not in the subdir");
    assert!(!tree.join("a").exists(), "nothing above the subdir");
    assert_eq!(tree_digest(&tree).expect("digest"), digest);

    let (whole, _) = checkout_in(&store, &url, &commit, None).expect("whole");
    assert_ne!(digest, whole, "the subdir and the root are two outputs");
    let parent = "a".to_string();
    let (other, _) = checkout_in(&store, &url, &commit, Some(&parent)).expect("parent");
    assert_ne!(digest, other, "two subdirs are two outputs");
}

#[test]
fn without_a_subdir_the_whole_root_is_the_tree() {
    let (_dir, url, commit) = nested_remote();
    let root = tempfile::tempdir().expect("tempdir");
    let (_, tree) = checkout_in(&root.path().join("store"), &url, &commit, None).expect("whole");
    assert!(tree.join("top").exists());
    assert!(tree.join("a/b/file").exists());
}

#[test]
fn a_missing_or_file_subdir_fails_naming_the_commit() {
    let (_dir, url, commit) = nested_remote();
    let root = tempfile::tempdir().expect("tempdir");
    let store = root.path().join("store");

    let missing = "nope".to_string();
    let error = checkout_in(&store, &url, &commit, Some(&missing)).expect_err("fails");
    println!("missing subdir: {error}");
    assert!(error.to_string().contains(&commit), "{error}");
    assert!(
        error.to_string().contains("top level holds: a, top"),
        "{error}"
    );

    let file = "top".to_string();
    let error = checkout_in(&store, &url, &commit, Some(&file)).expect_err("fails");
    println!("file subdir: {error}");
    assert!(error.to_string().contains("is a file"), "{error}");

    // Nothing was stored by either.
    let store = Store::open(&store).expect("store");
    // A failed body is recorded as failed, and names no output.
    assert!(
        step_records(&gaia_step::logs_dir(&store))
            .iter()
            .all(|r| r.report.failed && r.outputs.is_empty())
    );
}

/// A fetch killed part way (SIGKILL, as a cancelled run kills it) leaves git's
/// lock files; the step removes those its fetch made, so the next fetch into
/// the cache works. A lock that was there before the fetch is not its own and
/// is left.
#[test]
fn a_killed_fetch_leaves_no_lock_of_its_own() {
    let remote = remote();
    let root = tempfile::tempdir().expect("tempdir");
    let store = root.path().join("store");
    checkout(&store, &remote.url, &remote.first).expect("the first commit");
    let cache = gaia_source_git::cache_repository(
        &cache_dir(&Store::open(&store).expect("store")),
        &remote.url,
    );
    assert!(cache.join("HEAD").is_file(), "{}", cache.display());
    // Another process's lock, there before the fetch.
    let other = cache.join("packed-refs.lock");
    std::fs::write(&other, "").expect("plant");
    // git, but a fetch makes git's locks and is killed.
    let killed = root.path().join("killed-git");
    std::fs::write(
        &killed,
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" fetch \"*) touch \"$2/shallow.lock\"; mkdir -p \"$2/refs/heads\"; touch \"$2/refs/heads/main.lock\"; kill -KILL $$;; esac\nexec {GIT} \"$@\"\n"
        ),
    )
    .expect("killed-git");
    std::fs::set_permissions(&killed, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let error = checkout_with(
        &killed.display().to_string(),
        &store,
        &remote.url,
        &remote.second,
        None,
    )
    .expect_err("the fetch is killed");
    println!("killed fetch: {error}");
    assert!(
        !cache.join("shallow.lock").exists(),
        "its shallow.lock is left"
    );
    assert!(
        !cache.join("refs/heads/main.lock").exists(),
        "its ref lock is left"
    );
    assert!(other.exists(), "another process's lock was removed");
    std::fs::remove_file(&other).expect("the other process is done");
    checkout(&store, &remote.url, &remote.second).expect("the next fetch works");
}

/// A remote that cannot be reached, its commit in a clone on this machine:
/// taken from the clone, the same tree as from the remote itself.
#[test]
fn a_commit_is_taken_from_a_local_clone_before_the_remote() {
    let remote = remote();
    let root = tempfile::tempdir().expect("tempdir");
    let (from_remote, _) =
        checkout(&root.path().join("store"), &remote.url, &remote.first).expect("remote");
    let work = remote.bare.with_file_name("work");
    let nowhere = "https://gaia-test.invalid/nobody/nothing.git";
    let (from_local, _) = checkout_from(
        &root.path().join("store2"),
        nowhere,
        &[Path::new("/nonexistent/clone"), &work],
        &remote.first,
    )
    .expect("from the second clone");
    assert_eq!(from_local, from_remote, "the same commit, the same tree");
    // The URL may itself be a path: the clone's.
    let (from_path, _) = checkout(
        &root.path().join("store3"),
        &work.display().to_string(),
        &remote.second,
    )
    .expect("from a path");
    let (second, _) =
        checkout(&root.path().join("store4"), &remote.url, &remote.second).expect("remote");
    assert_eq!(from_path, second);
}

/// A commit no place has: the error names it and every place asked, in
/// order, with what each said.
#[test]
fn a_commit_found_nowhere_names_every_place_asked() {
    let remote = remote();
    let root = tempfile::tempdir().expect("tempdir");
    let missing = "3333333333333333333333333333333333333333";
    let work = remote.bare.with_file_name("work");
    let error = checkout_from(
        &root.path().join("store"),
        &remote.url,
        &[&work, Path::new("/nonexistent/clone")],
        missing,
    )
    .expect_err("found nowhere")
    .to_string();
    println!("{error}");
    assert!(error.contains(missing), "{error}");
    assert!(error.contains("from any of the 3 places asked"), "{error}");
    let at = |place: &str| {
        error
            .find(&format!("\n  {place}: "))
            .unwrap_or_else(|| panic!("{place} not named: {error}"))
    };
    assert!(at(&work.display().to_string()) < at("/nonexistent/clone"));
    assert!(at("/nonexistent/clone") < at(&remote.url));
}
