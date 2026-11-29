//! A git source's objects (`objects = true`): beside its tree, a make build
//! gets a bare repository at `$(DEPS)/<name>.git` that holds the locked
//! commit and what it reaches, under one ref. Cargo fetches a git
//! dependency from it, offline, through git's `insteadOf`, and the lock
//! stays as it was. Without the option nothing is mounted.

use crate::prefetch::{available, write};
use std::path::Path;
use std::process::{Command, Output};

/// Where the dependency lives for Cargo and for Gaia's lock; nothing
/// answers there. The build reaches it through `insteadOf`, Gaia through
/// the user config's `[git.local]`.
const REMOTE: &str = "https://gaia-test.invalid/nobody/dep.git";

pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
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

/// The dependency's repository at `dir/dep`: a crate in two commits on
/// `main` (the locked one is the second), a tag on the first, and a branch
/// `other` with a commit the locked one does not reach. The locked commit
/// and the unreachable one.
pub(crate) fn dep_repo(dir: &Path) -> (String, String) {
    let dep = dir.join("dep");
    std::fs::create_dir_all(&dep).expect("mkdir");
    git(&dep, &["init", "--quiet", "--initial-branch", "main"]);
    write(
        &dep.join("Cargo.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&dep.join("src/lib.rs"), "pub fn word() -> u8 { 1 }\n");
    git(&dep, &["add", "--all"]);
    git(&dep, &["commit", "--quiet", "--message", "one"]);
    git(&dep, &["tag", "v1"]);
    write(&dep.join("src/lib.rs"), "pub fn word() -> u8 { 2 }\n");
    git(&dep, &["commit", "--quiet", "--all", "--message", "two"]);
    let locked = git(&dep, &["rev-parse", "HEAD"]);
    git(&dep, &["checkout", "--quiet", "-b", "other"]);
    write(&dep.join("elsewhere"), "not reachable from the lock\n");
    git(&dep, &["add", "--all"]);
    git(&dep, &["commit", "--quiet", "--message", "other"]);
    let other = git(&dep, &["rev-parse", "HEAD"]);
    git(&dep, &["checkout", "--quiet", "main"]);
    (locked, other)
}

/// `program` at `at` in the root at `dir`, with the libraries it loads.
fn place(dir: &Path, program: &Path, at: &str) {
    let copy = |from: &Path, at: &Path| {
        let to = dir.join(at.strip_prefix("/").expect("absolute"));
        if !to.exists() {
            std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
            gaia_store::copy_file(from, &to).expect("copy");
        }
    };
    let program = std::fs::canonicalize(program).expect("a program");
    copy(&program, Path::new(at));
    let listed = Command::new("ldd").arg(&program).output().expect("ldd");
    for line in String::from_utf8_lossy(&listed.stdout).lines() {
        for word in line.split_whitespace().filter(|w| w.starts_with('/')) {
            let library = Path::new(word);
            copy(&std::fs::canonicalize(library).expect("a library"), library);
        }
    }
}

/// A root with make, a shell, git (with `git-upload-pack` where this git
/// looks for it) and, when `cargo`, this build's own Cargo.
pub(crate) fn root(dir: &Path, cargo: bool) {
    place(dir, Path::new("/usr/bin/sh"), "/bin/sh");
    for name in ["make", "cat", "mkdir", "cp", "git"] {
        place(
            dir,
            &Path::new("/usr/bin").join(name),
            &format!("/usr/bin/{name}"),
        );
    }
    let exec = git(Path::new("/"), &["--exec-path"]);
    place(
        dir,
        Path::new("/usr/bin/git"),
        &format!("{exec}/git-upload-pack"),
    );
    if cargo {
        place(dir, Path::new(env!("CARGO")), "/usr/bin/cargo");
    }
}

/// The git `insteadOf` that sends `REMOTE` to the mounted repository, as
/// environment words for a Makefile.
fn instead_of(repo: &str) -> String {
    format!(
        "GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=url.file://{repo}.insteadOf GIT_CONFIG_VALUE_0={REMOTE}"
    )
}

/// A product of one make component `app`: `src` a path with `makefile`,
/// `dep` the git source at `commit` (`objects` as given), and `root`.
pub(crate) fn product(dir: &Path, commit: &str, objects: bool, makefile: &str) {
    write(
        &dir.join("boards/pc/board.toml"),
        "version = 1\nname = \"pc\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    let objects = if objects { "objects = true\n" } else { "" };
    write(
        &dir.join("components/app/component.toml"),
        &format!(
            "version = 1\nname = \"app\"\n[sources.src]\npath = \"src\"\n[sources.dep]\ngit = \"{REMOTE}\"\nref = \"{commit}\"\n{objects}[sources.root]\npath = \"root\"\n[build]\nbuilder = \"make\"\nsource = \"src\"\n"
        ),
    );
    write(&dir.join("components/app/src/Makefile"), makefile);
    write(
        &dir.join("recipes/tarball.toml"),
        "version = 1\nname = \"tarball\"\n[stages]\ntar = \"gaia.compress.tar\"\n[inputs]\nbuild = [\"tar.tree\"]\n[outputs]\ntar = \"tar.archive\"\n",
    );
    write(
        &dir.join("product.toml"),
        "version = 1\nname = \"app\"\n[components]\napp = \"components/app/component.toml\"\n[[images]]\nname = \"a\"\nboard = \"boards/pc/board.toml\"\ncomponents = [\"app\"]\nrecipe = \"tarball\"\n",
    );
    write(&dir.join("gaia.lock"), "version = 1\n");
    // The commit is found in the clone on this machine, never at REMOTE.
    write(
        &dir.join("config/gaia/config.toml"),
        &format!(
            "[git.local]\n\"{REMOTE}\" = \"{}\"\n",
            dir.join("dep").display()
        ),
    );
}

/// A crate in `src` with a git dependency on `REMOTE` at `commit`, and the
/// Cargo.lock Cargo makes for it here, from the clone. The lock's bytes.
fn app_crate(dir: &Path, commit: &str) -> Vec<u8> {
    let src = dir.join("components/app/src");
    write(
        &src.join("Cargo.toml"),
        &format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ndep = {{ git = \"{REMOTE}\", rev = \"{commit}\" }}\n"
        ),
    );
    write(&src.join("src/main.rs"), "fn main() { dep::word(); }\n");
    let out = Command::new(env!("CARGO"))
        .arg("generate-lockfile")
        .current_dir(&src)
        .env("CARGO_HOME", dir.join("cargo-home"))
        // From the clone through `insteadOf`: no network, yet not offline,
        // whatever the shell running the tests says.
        .env("CARGO_NET_OFFLINE", "false")
        .env("CARGO_NET_GIT_FETCH_WITH_CLI", "true")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.file://{}.insteadOf", dir.join("dep").display()),
        )
        .env("GIT_CONFIG_VALUE_0", REMOTE)
        .output()
        .expect("cargo");
    assert!(
        out.status.success(),
        "cargo generate-lockfile: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(src.join("Cargo.lock")).expect("Cargo.lock")
}

/// `gaia` in `dir`, with the test's own store and user config.
pub(crate) fn gaia(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(args)
        .current_dir(dir)
        .env("GAIA_STORE", dir.join("store"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("runs");
    println!("$ gaia {}", args.join(" "));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    out
}

pub(crate) fn ok(out: &Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The latest run's steps.
fn steps(dir: &Path) -> Vec<serde_json::Value> {
    let mut files: Vec<_> = std::fs::read_dir(dir.join("runs"))
        .expect("runs")
        .map(|e| e.expect("entry").path())
        .collect();
    files.sort();
    let run: serde_json::Value =
        serde_json::from_slice(&std::fs::read(files.last().expect("a run")).expect("read"))
            .expect("json");
    run["steps"].as_array().expect("steps").clone()
}

/// Where in the store the latest run's `step` put its output `port`.
pub(crate) fn made(dir: &Path, step: &str, port: &str) -> std::path::PathBuf {
    let reference = steps(dir)
        .iter()
        .find(|s| s["step"] == step)
        .and_then(|s| s["outputs"][port].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("no {step} step with {port}"));
    gaia_store::Store::open(dir.join("store"))
        .expect("store")
        .path(&reference.parse().expect("an object reference"))
}

/// Cargo in the sandbox, network off: `cargo vendor --locked` fetches the
/// git dependency (by HEAD and branches, as Cargo asks) from the mounted
/// repository through `insteadOf`, and writes back the same Cargo.lock.
const CARGO_MAKEFILE: &str = "all:\n\tmkdir -p $(OUT) /work/build/app\n\tcp -r $(SRC)/Cargo.toml $(SRC)/Cargo.lock $(SRC)/src /work/build/app/\n\tcd /work/build/app && INSTEAD CARGO_HOME=/work/build/cargo CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_NET_RETRY=0 cargo vendor --locked $(OUT)/vendor > /dev/null\n\tcp /work/build/app/Cargo.lock $(OUT)/Cargo.lock\n";

fn cargo_makefile() -> String {
    CARGO_MAKEFILE.replace("INSTEAD", &instead_of("$(DEPS)/dep.git"))
}

#[test]
fn cargo_fetches_a_git_dependency_from_the_sources_objects() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    let (commit, _) = dep_repo(dir);
    product(dir, &commit, true, &cargo_makefile());
    let lock = app_crate(dir, &commit);
    root(&dir.join("components/app/root"), true);
    ok(&gaia(dir, &["lock", "product.toml"]));
    ok(&gaia(
        dir,
        &["build", "product.toml", "--until", "app.build"],
    ));
    let out = made(dir, "gaia.build.make", "out");
    assert_eq!(
        std::fs::read(out.join("Cargo.lock")).expect("the build's Cargo.lock"),
        lock,
        "Cargo.lock byte for byte as it was"
    );
    assert_eq!(
        std::fs::read_to_string(out.join("vendor/dep/src/lib.rs")).expect("vendored"),
        "pub fn word() -> u8 { 2 }\n",
        "the locked commit's source"
    );
}

#[test]
fn without_objects_a_build_gets_no_repository() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    let (commit, _) = dep_repo(dir);
    product(dir, &commit, false, &cargo_makefile());
    app_crate(dir, &commit);
    root(&dir.join("components/app/root"), true);
    ok(&gaia(dir, &["lock", "product.toml"]));
    let out = gaia(dir, &["build", "product.toml", "--until", "app.build"]);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "no objects, no fetch: {err}");
    assert!(
        err.contains(&format!("unable to update {REMOTE}")),
        "Cargo's fetch fails: {err}"
    );
    assert!(
        steps(dir)
            .iter()
            .all(|s| s["step"] != "gaia.source.git-objects"),
        "no objects step"
    );
}

#[test]
fn the_repository_holds_the_locked_commit_its_history_and_one_ref() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    let (commit, other) = dep_repo(dir);
    // Inside the sandbox: its refs, its objects, and a fetch by the commit.
    let makefile = format!(
        "R = $(DEPS)/dep.git\nG = GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null git\nall:\n\tmkdir -p $(OUT)\n\t$(G) --git-dir $(R) for-each-ref --format='%(refname) %(objectname)' > $(OUT)/refs\n\t$(G) --git-dir $(R) symbolic-ref HEAD > $(OUT)/head\n\t$(G) --git-dir $(R) rev-list --all --objects > $(OUT)/objects\n\t$(G) init --quiet --bare /work/build/c\n\t$(G) --git-dir /work/build/c fetch --quiet file://$(R) {commit}\n\t$(G) --git-dir /work/build/c rev-parse FETCH_HEAD > $(OUT)/fetched\n"
    );
    product(dir, &commit, true, &makefile);
    root(&dir.join("components/app/root"), false);
    ok(&gaia(dir, &["lock", "product.toml"]));
    ok(&gaia(
        dir,
        &["build", "product.toml", "--until", "app.build"],
    ));
    let out = made(dir, "gaia.build.make", "out");
    let read = |name: &str| std::fs::read_to_string(out.join(name)).expect(name);
    assert_eq!(
        read("refs"),
        format!("refs/heads/locked {commit}\n"),
        "one ref"
    );
    assert_eq!(read("head"), "refs/heads/locked\n");
    assert_eq!(read("fetched"), format!("{commit}\n"), "fetched by its id");
    let mut objects: Vec<String> = read("objects").lines().map(str::to_string).collect();
    objects.sort();
    let mut reachable: Vec<String> = git(&dir.join("dep"), &["rev-list", "--objects", &commit])
        .lines()
        .map(str::to_string)
        .collect();
    reachable.sort();
    assert_eq!(objects, reachable, "the commit's closure, all of it");
    assert!(!read("objects").contains(&other), "not the other branch");

    // In the store: no tag, no hooks, no other ref, nothing but the pack.
    assert_only_the_repository(&made(dir, "gaia.source.git-objects", "repo"));
}

/// The stored repository holds `HEAD`, `config`, the one ref and the
/// pack: no lock file, no commit-graph, nothing maintenance writes.
fn assert_only_the_repository(repo: &Path) {
    let mut files: Vec<String> = Vec::new();
    let mut stack = vec![repo.to_path_buf()];
    while let Some(at) = stack.pop() {
        for entry in std::fs::read_dir(&at).expect("read") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let name = path.strip_prefix(repo).expect("inside");
                files.push(name.display().to_string());
            }
        }
    }
    assert!(
        files.iter().all(|f| !f.ends_with(".lock")),
        "no lock files: {files:?}"
    );
    let (packs, mut rest): (Vec<String>, Vec<String>) = files
        .into_iter()
        .partition(|f| f.starts_with("objects/pack/pack-"));
    rest.sort();
    assert_eq!(rest, ["HEAD", "config", "refs/heads/locked"], "{rest:?}");
    assert!(
        packs.iter().any(|f| f.ends_with(".pack")) && packs.iter().any(|f| f.ends_with(".idx")),
        "one pack: {packs:?}"
    );
}

/// git configured, through its environment, to run maintenance after a
/// fetch in the foreground and always to write a commit-graph: what a
/// detached `git maintenance run --auto` may do while the store reads the
/// repository, here every time and before the step ends. The node's git
/// runs none of it.
#[test]
fn the_nodes_git_runs_no_maintenance_in_the_repository_it_stores() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    let (commit, _) = dep_repo(dir);
    product(
        dir,
        &commit,
        true,
        "all:\n\tmkdir -p $(OUT)\n\tcat $(DEPS)/dep.git/HEAD > $(OUT)/head\n",
    );
    root(&dir.join("components/app/root"), false);
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("sh")
            .stdout,
    )
    .expect("utf-8");
    let wrapper = dir.join("git-with-maintenance");
    write(
        &wrapper,
        &format!(
            "#!/bin/sh\nexport GIT_CONFIG_COUNT=3\nexport GIT_CONFIG_KEY_0=maintenance.autoDetach GIT_CONFIG_VALUE_0=false\nexport GIT_CONFIG_KEY_1=maintenance.commit-graph.enabled GIT_CONFIG_VALUE_1=true\nexport GIT_CONFIG_KEY_2=maintenance.commit-graph.auto GIT_CONFIG_VALUE_2=-1\nexec {} \"$@\"\n",
            real.trim()
        ),
    );
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let tool = format!("git={}", wrapper.display());
    ok(&gaia(dir, &["lock", "product.toml", "--tool", &tool]));
    ok(&gaia(
        dir,
        &[
            "build",
            "product.toml",
            "--until",
            "app.build",
            "--tool",
            &tool,
        ],
    ));
    assert_only_the_repository(&made(dir, "gaia.source.git-objects", "repo"));
}
