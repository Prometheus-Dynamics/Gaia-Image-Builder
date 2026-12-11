//! A component's `[prefetch]`: the one make build with the network, its
//! output locked by digest. `gaia plan` and `gaia build` refuse it until
//! `gaia lock` has run it and recorded the digest of what it made; the
//! component's make build then takes it at /deps/prefetch, offline;
//! `--check` refuses a description changed since, offline and running
//! nothing; and a build whose prefetch makes something else than the lock
//! records fails, naming both digests. Recording plans only the
//! prefetch and what it takes, so a product that extends a base whose
//! images need a setting given at plan time (`--setting`) records its
//! prefetch with none.

use std::path::Path;
use std::process::{Command, Output};

const BWRAP: &str = "/usr/bin/bwrap";

pub(crate) fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// Whether a sandbox can run here.
pub(crate) fn available() -> bool {
    let ok = Path::new(BWRAP).exists()
        && Command::new(BWRAP)
            .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
            .status()
            .is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var_os("GAIA_REQUIRE_SANDBOX").is_none(),
            "GAIA_REQUIRE_SANDBOX is set, and no sandbox runs here"
        );
        println!("SKIPPED: no bubblewrap with user namespaces here");
    }
    ok
}

/// A root filesystem in `dir` with this machine's `make`, `sh`, `cat` and
/// `mkdir` and every library they load, each at the path it has here.
pub(crate) fn make_root(dir: &Path) {
    let place = |from: &Path, at: &Path| {
        let to = dir.join(at.strip_prefix("/").expect("absolute"));
        if !to.exists() {
            std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
            gaia_store::copy_file(from, &to).expect("copy");
        }
    };
    for (name, at) in [
        ("make", "/usr/bin/make"),
        ("sh", "/bin/sh"),
        ("cat", "/bin/cat"),
        ("mkdir", "/bin/mkdir"),
    ] {
        let program = std::fs::canonicalize(format!("/usr/bin/{name}")).expect("a program");
        place(&program, Path::new(at));
        let listed = Command::new("ldd").arg(&program).output().expect("ldd");
        for line in String::from_utf8_lossy(&listed.stdout).lines() {
            for word in line.split_whitespace().filter(|w| w.starts_with('/')) {
                let library = Path::new(word);
                place(&std::fs::canonicalize(library).expect("a library"), library);
            }
        }
    }
}

const COMPONENT: &str = "version = 1\nname = \"app\"\n[sources.src]\npath = \"src\"\n[sources.fetch]\npath = \"fetch\"\n[sources.root]\npath = \"root\"\n[build]\nbuilder = \"make\"\nsource = \"src\"\n[prefetch]\nbuilder = \"make\"\nsource = \"fetch\"\nnetwork = true\noutputs = [\"repo/lib.jar\"]\n";

pub(crate) fn fixture(dir: &Path) {
    write(
        &dir.join("boards/pc/board.toml"),
        "version = 1\nname = \"pc\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    write(&dir.join("components/app/component.toml"), COMPONENT);
    write(
        &dir.join("components/app/fetch/Makefile"),
        "all:\n\tmkdir -p $(OUT)/repo\n\techo fetched > $(OUT)/repo/lib.jar\n",
    );
    write(
        &dir.join("components/app/src/Makefile"),
        "all:\n\tmkdir -p $(OUT)\n\tcat $(DEPS)/prefetch/repo/lib.jar > $(OUT)/app\n",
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

fn gaia(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(args)
        .current_dir(dir)
        .env("GAIA_STORE", dir.join("store"))
        // On this machine: the pinned root is podman's work, and another test's.
        .env("GAIA_BUILDROOT_ROOT", "machine")
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("runs");
    println!("$ gaia {}", args.join(" "));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    out
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The digest the lock records for `app.prefetch`.
fn locked(dir: &Path) -> String {
    let text = std::fs::read_to_string(dir.join("gaia.lock")).expect("lock");
    let entry = text
        .split("[source.\"app.prefetch\"]")
        .nth(1)
        .unwrap_or_else(|| panic!("no app.prefetch in the lock:\n{text}"));
    assert!(entry.contains("kind = \"fixed\""), "{text}");
    let line = entry
        .lines()
        .find(|line| line.starts_with("digest = "))
        .expect("a digest");
    line.trim_start_matches("digest = ")
        .trim_matches('"')
        .to_string()
}

#[test]
fn a_prefetch_is_recorded_by_gaia_lock_and_its_drift_fails_the_build() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    fixture(dir);

    // Not in the lock: refused, saying what to run.
    let out = gaia(dir, &["plan", "product.toml"]);
    assert_eq!(out.status.code(), Some(2));
    let err = stderr(&out);
    assert!(err.contains("prefetch"), "{err}");
    assert!(err.contains("run `gaia lock`"), "{err}");
    let out = gaia(dir, &["lock", "product.toml", "--check"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));

    // `gaia lock` runs it and records what it made.
    let out = gaia(dir, &["lock", "product.toml"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let digest = locked(dir);
    assert!(
        digest.starts_with("sha256:") && digest.len() == 71,
        "{digest}"
    );
    let leftovers: Vec<_> = std::fs::read_dir(dir)
        .expect("dir")
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".gaia.lock.record")
        })
        .collect();
    assert!(leftovers.is_empty(), "the partial lock is removed");
    let out = gaia(dir, &["lock", "product.toml", "--check"]);
    assert!(out.status.success(), "{}", stderr(&out));
    // A second lock keeps the entry as it is.
    let out = gaia(dir, &["lock", "product.toml"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(locked(dir), digest);

    // The build takes it at /deps/prefetch.
    let out = gaia(dir, &["plan", "product.toml"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let plan = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        plan.contains("app.prefetch.tree -> app.build.deps"),
        "{plan}"
    );
    let out = gaia(dir, &["build", "product.toml", "--until", "app.build"]);
    assert!(out.status.success(), "{}", stderr(&out));

    // What the prefetch makes no longer what the lock records: the build
    // fails with both digests.
    let other = format!("sha256:{}", "0".repeat(64));
    let text = std::fs::read_to_string(dir.join("gaia.lock")).expect("lock");
    let stale = text.replace(&digest, &other);
    write(&dir.join("gaia.lock"), &stale);
    let out = gaia(dir, &["build", "product.toml", "--until", "app.build"]);
    assert!(!out.status.success());
    assert_eq!(
        std::fs::read_to_string(dir.join("gaia.lock")).expect("lock"),
        stale,
        "a build never writes the lock"
    );
    let err = stderr(&out);
    assert!(
        err.contains(&format!("the prefetch made {digest}")),
        "{err}"
    );
    assert!(err.contains(&format!("the lock records {other}")), "{err}");
    // `--update` records it again.
    let out = gaia(dir, &["lock", "product.toml", "--update", "app.prefetch"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(locked(dir), digest, "the same fetch, the same tree");

    // A changed description: `--check` fails, offline, running nothing.
    write(
        &dir.join("components/app/component.toml"),
        &COMPONENT.replace(
            "network = true\n",
            "network = true\nenv = { MIRROR = \"b\" }\n",
        ),
    );
    let out = gaia(dir, &["lock", "product.toml", "--check"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("app.prefetch"), "{}", stderr(&out));
    let out = gaia(dir, &["plan", "product.toml"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("another description"),
        "{}",
        stderr(&out)
    );
}

/// The examples' zero-3e-demo, its hello-rust generating with `@slot@`
/// (an image setting given only at plan time), extended by an app product
/// that adds a component with a prefetch: `gaia lock` records the prefetch
/// with no setting, `--check` passes offline, and the product's plan is
/// what needs the setting.
#[test]
fn a_prefetch_records_without_the_settings_the_base_images_need() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    let repo = crate::recipes::repo();
    crate::os::copy_dir(&repo.join("examples"), &dir.join("examples"));
    crate::os::copy_dir(&repo.join("recipes"), &dir.join("recipes"));
    let hello = dir.join("examples/components/hello-rust/component.toml");
    let text = std::fs::read_to_string(&hello).expect("read");
    write(
        &hello,
        &format!(
            "{text}\n[generate]\ntool = {{ source = \"src\", package = \"hello-rust\" }}\ndescription = \"daemon\"\nargs = [\"tree\", \"--slot\", \"@slot@\", \"@description@\", \"-o\", \"@out@/board.dts\"]\noutputs = [\"board.dts\"]\n"
        ),
    );
    let board = dir.join("examples/boards/zero-3e/board.toml");
    let text = std::fs::read_to_string(&board).expect("read");
    write(
        &board,
        &format!("{text}\n[descriptions]\ndaemon = \"daemon-board.toml\"\n"),
    );
    write(
        &dir.join("examples/boards/zero-3e/daemon-board.toml"),
        "id = \"zero-3e\"\n",
    );

    write(&dir.join("app/component.toml"), COMPONENT);
    write(
        &dir.join("app/fetch/Makefile"),
        "all:\n\tmkdir -p $(OUT)/repo\n\techo fetched > $(OUT)/repo/lib.jar\n",
    );
    write(&dir.join("app/src/Makefile"), "all:\n\tmkdir -p $(OUT)\n");
    make_root(&dir.join("app/root"));
    write(
        &dir.join("product.toml"),
        "version = 1\nextends = \"examples/products/zero-3e-demo/product.toml\"\nname = \"app\"\n[components]\napp = \"app/component.toml\"\n[[images]]\nname = \"zero-3e-demo\"\ncomponents = [\"app\"]\n",
    );
    gaia_store::copy_file(
        dir.join("examples/products/zero-3e-demo/gaia.lock"),
        dir.join("gaia.lock"),
    )
    .expect("the base's lock");

    let out = gaia(dir, &["lock", "product.toml"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let digest = locked(dir);
    assert!(digest.starts_with("sha256:"), "{digest}");
    let out = gaia(dir, &["lock", "product.toml", "--check"]);
    assert!(out.status.success(), "{}", stderr(&out));

    // The product's own plan needs the slot, which the lock never did.
    let out = gaia(dir, &["plan", "product.toml"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("names @slot@, and the image zero-3e-demo sets no `slot`"),
        "{}",
        stderr(&out)
    );
}
