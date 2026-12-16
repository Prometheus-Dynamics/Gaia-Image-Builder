//! A git source's commit from a repository on this machine: named by the
//! description as a path (`git = "../clone"`), or found in a local clone
//! of a remote (`--git-local`, the user config's `[git.local]`) before the
//! remote is asked. The lock records the commit, the URL as described
//! (a path relative to the lock) and no path of a clone; a commit found
//! nowhere names every place asked.

use crate::prefetch::{available, make_root, write};
use std::path::Path;
use std::process::{Command, Output};

const REMOTE: &str = "https://gaia-test.invalid/nobody/app.git";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.org")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.org")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A clone at `dir/clone` whose `main` holds a Makefile; its commit.
fn clone(dir: &Path) -> String {
    let clone = dir.join("clone");
    std::fs::create_dir_all(&clone).expect("mkdir");
    git(&clone, &["init", "--quiet", "--initial-branch", "main"]);
    write(
        &clone.join("Makefile"),
        "all:\n\tmkdir -p $(OUT)\n\tcat $(SRC)/word > $(OUT)/word\n",
    );
    write(&clone.join("word"), "from the clone\n");
    git(&clone, &["add", "--all"]);
    git(&clone, &["commit", "--quiet", "--message", "only here"]);
    git(&clone, &["rev-parse", "HEAD"])
}

/// A product of one make component whose `src` is `git = <url>` at `rev`.
fn product(dir: &Path, url: &str, rev: &str) {
    write(
        &dir.join("boards/pc/board.toml"),
        "version = 1\nname = \"pc\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    write(
        &dir.join("components/app/component.toml"),
        &format!(
            "version = 1\nname = \"app\"\n[sources.src]\ngit = \"{url}\"\nref = \"{rev}\"\n[sources.root]\npath = \"root\"\n[build]\nbuilder = \"make\"\nsource = \"src\"\n"
        ),
    );
    make_root(&dir.join("components/app/root"));
    write(
        &dir.join("recipes/tarball.toml"),
        "version = 1\nname = \"tarball\"\n[stages]\ntar = \"gaia.compress.tar\"\n[inputs]\nbuild = [\"tar.tree\"]\n[outputs]\ntar = \"tar.archive\"\n",
    );
    write(
        &dir.join("product.toml"),
        "version = 1\nname = \"app\"\n[components]\napp = \"components/app/component.toml\"\n[[images]]\nname = \"a\"\nboard = \"boards/pc/board.toml\"\ncomponents = [\"app\"]\nrecipe = \"tarball\"\n",
    );
    write(&dir.join("gaia.lock"), "version = 1\n");
}

/// `gaia` in `dir` with a store of `store`'s name and a user config
/// directory of the test's own (`config/`), never the user's.
fn gaia(dir: &Path, store: &str, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(args)
        .current_dir(dir)
        .env("GAIA_STORE", dir.join(store).join("store"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("runs");
    println!("$ gaia {}", args.join(" "));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    out
}

fn ok(out: &Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The tree the git source step made in the latest run of `store`.
fn source_tree(dir: &Path, store: &str) -> String {
    let runs = dir.join(store).join("runs");
    let mut files: Vec<_> = std::fs::read_dir(&runs)
        .expect("runs")
        .map(|e| e.expect("entry").path())
        .collect();
    files.sort();
    let run: serde_json::Value =
        serde_json::from_slice(&std::fs::read(files.last().expect("a run")).expect("read"))
            .expect("json");
    let step = run["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["step"] == "gaia.source.git")
        .expect("a git step");
    step["outputs"]["tree"]
        .as_str()
        .expect("a tree:sha256:… reference")
        .to_string()
}

#[test]
fn a_git_source_may_name_a_repository_on_this_machine() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    let commit = clone(dir);
    // Relative to the component file, by branch: the lock asks the clone.
    product(dir, "../../clone", "main");
    ok(&gaia(dir, "s1", &["lock", "product.toml"]));
    let lock = std::fs::read_to_string(dir.join("gaia.lock")).expect("lock");
    assert!(lock.contains(&format!("commit = \"{commit}\"")), "{lock}");
    assert!(
        lock.contains("url = \"./clone\""),
        "relative to the lock: {lock}"
    );
    assert!(
        !lock.contains(&dir.display().to_string()),
        "no path of this machine: {lock}"
    );
    ok(&gaia(dir, "s1", &["lock", "product.toml", "--check"]));
    ok(&gaia(
        dir,
        "s1",
        &["build", "product.toml", "--until", "app.build"],
    ));
    let from_path = source_tree(dir, "s1");

    // The same commit, the source now its remote and the clone named on
    // this machine only: the same tree, and a lock with no clone in it.
    product(dir, REMOTE, &commit);
    ok(&gaia(dir, "s2", &["lock", "product.toml"]));
    let lock = std::fs::read_to_string(dir.join("gaia.lock")).expect("lock");
    assert!(lock.contains(REMOTE) && lock.contains(&commit), "{lock}");
    assert!(!lock.contains("clone"), "no clone in the lock: {lock}");
    let flag = format!("{REMOTE}={}", dir.join("clone").display());
    ok(&gaia(
        dir,
        "s2",
        &[
            "build",
            "product.toml",
            "--until",
            "app.build",
            "--git-local",
            &flag,
        ],
    ));
    assert_eq!(
        source_tree(dir, "s2"),
        from_path,
        "the same commit, the same tree"
    );

    // From the user config instead of a flag, a relative path from it.
    write(
        &dir.join("config/gaia/config.toml"),
        &format!("[git.local]\n\"{REMOTE}\" = \"../../clone\"\n"),
    );
    ok(&gaia(
        dir,
        "s3",
        &["build", "product.toml", "--until", "app.build"],
    ));
    assert_eq!(source_tree(dir, "s3"), from_path);
    let relocked = std::fs::read_to_string(dir.join("gaia.lock")).expect("lock");
    assert_eq!(
        relocked, lock,
        "where the commit came from never changes the lock"
    );
    ok(&gaia(dir, "s3", &["lock", "product.toml", "--check"]));
}

#[test]
fn a_commit_found_nowhere_names_the_source_the_commit_and_each_place() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    clone(dir);
    let missing = "4444444444444444444444444444444444444444";
    product(dir, REMOTE, missing);
    ok(&gaia(dir, "s1", &["lock", "product.toml"]));
    let flag = format!("{REMOTE}={}", dir.join("clone").display());
    let out = gaia(
        dir,
        "s1",
        &[
            "build",
            "product.toml",
            "--until",
            "app.build",
            "--git-local",
            &flag,
        ],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("app.src"), "the source: {err}");
    assert!(err.contains(missing), "the commit: {err}");
    assert!(err.contains("from any of the 2 places asked"), "{err}");
    assert!(
        err.contains(&format!("  {}: ", dir.join("clone").display())),
        "{err}"
    );
    assert!(err.contains(&format!("  {REMOTE}: ")), "{err}");
}
