//! The `gaia` binary on a product it only plans: nothing is fetched or
//! built.

use std::path::Path;
use std::process::{Command, Output};

const URL: &str = "https://github.com/vasilakisfil/hello.service";
const COMMIT: &str = "3b9ee52ca0dbddcb64eb835e847f2059a8008ac5";

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn product(dir: &Path) {
    write(
        &dir.join("boards/pc/board.toml"),
        "version = 1\nname = \"pc\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    write(
        &dir.join("components/hello/component.toml"),
        &format!(
            "version = 1\nname = \"hello\"\n[sources.src]\ngit = \"{URL}\"\nref = \"master\"\n[sources.vendor]\npath = \"vendor\"\n[sources.root]\nimage = \"docker.io/library/debian:trixie-slim\"\n[sources.toolchain]\nrust = \"1.99.0\"\ntargets = [\"x86_64-unknown-linux-musl\"]\n[build]\nbuilder = \"rust\"\nsource = \"src\"\n[build.settings]\npackage = \"hello-world\"\nfeatures = \"\"\ntriple = \"x86_64-unknown-linux-musl\"\ncpu = \"\"\n"
        ),
    );
    std::fs::create_dir_all(dir.join("components/hello/vendor")).expect("mkdir");
    write(
        &dir.join("recipes/tarball.toml"),
        "version = 1\nname = \"tarball\"\n[stages]\ntar = \"gaia.compress.tar\"\n[inputs]\nbuild = [\"tar.tree\"]\n[outputs]\ntar = \"tar.archive\"\n",
    );
    write(
        &dir.join("product.toml"),
        "version = 1\nname = \"hello\"\n[components]\nhello = \"components/hello/component.toml\"\n[[images]]\nname = \"a\"\nboard = \"boards/pc/board.toml\"\ncomponents = [\"hello\"]\nrecipe = \"tarball\"\n",
    );
    write(
        &dir.join("gaia.lock"),
        &format!(
            "version = 1\n\n[source.\"hello.src\"]\nkind = \"git\"\nurl = \"{URL}\"\nref = \"master\"\ncommit = \"{COMMIT}\"\n[source.\"hello.root\"]\nkind = \"image\"\nreference = \"docker.io/library/debian:trixie-slim\"\ndigest = \"sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2\"\n{}",
            toolchain_lock("hello", "x86_64-unknown-linux-musl")
        ),
    );
}

/// The lock entries of `name`'s Rust 1.99.0 toolchain for `triple`: each
/// release file, with a digest of its own (planning fetches nothing).
fn toolchain_lock(name: &str, triple: &str) -> String {
    gaia_describe::rust_pieces("1.99.0", &[triple.to_string()])
        .into_iter()
        .enumerate()
        .map(|(n, piece)| {
            format!(
                "[source.\"{name}.toolchain.{}\"]\nkind = \"download\"\nurl = \"{}\"\ndigest = \"sha256:{:064x}\"\n",
                piece.suffix,
                piece.url,
                n + 1
            )
        })
        .collect()
}

fn gaia(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(args)
        .current_dir(dir)
        .env("GAIA_STORE", dir.join("store"))
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("runs");
    println!("$ gaia {}", args.join(" "));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    out
}

#[test]
fn plan_prints_the_graph_and_runs_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    let out = gaia(dir.path(), &["plan", "product.toml"]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).expect("utf-8");
    for want in [
        "graph: 14 nodes, 14 edges",
        "hello.src.tree -> hello.build.source",
        "hello.toolchain.tree -> hello.build.toolchain",
        "hello.toolchain.rustc.unpacked.tree -> hello.toolchain.rustc",
        "hello.root.rootfs -> hello.build.root",
        "a::tar.archive -> host.a.tar",
        "plan: 14 steps",
        "a.tar  gaia:artifact",
    ] {
        assert!(text.contains(want), "no `{want}` in:\n{text}");
    }
    assert!(!dir.path().join("store").exists(), "plan touched the store");

    let out = gaia(dir.path(), &["plan", "product.toml", "--json"]);
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(json["graph"]["format"], "daedalus.graph");
    assert_eq!(json["plan"]["units"].as_array().map(Vec::len), Some(14));
}

#[test]
fn wrong_input_exits_2_naming_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    std::fs::remove_file(dir.path().join("gaia.lock")).expect("rm");
    let out = gaia(dir.path(), &["build", "product.toml"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("gaia.lock"));

    let out = gaia(dir.path(), &["plan", "product.toml", "--frob"]);
    assert_eq!(out.status.code(), Some(2));

    let out = gaia(dir.path(), &["show", "a.tar"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no build recorded"));

    let out = gaia(dir.path(), &["clean", "--dry-run"]);
    assert!(out.status.success());
}

/// `gaia clean` takes the Buildroot build records and kept make directories
/// of builds it does not keep, and `--dry-run` says so first.
#[test]
fn clean_takes_buildroot_records_of_builds_not_kept() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("store");
    gaia_store::Store::open(&store).expect("store");
    let key = "b".repeat(64);
    std::fs::create_dir_all(store.join("buildroot-builds")).expect("records");
    std::fs::write(
        store.join("buildroot-builds/old.json"),
        format!("{{\"key\": \"{key}\"}}"),
    )
    .expect("record");
    std::fs::create_dir_all(store.join("buildroot-resume").join(&key).join("out"))
        .expect("kept dir");
    let out = gaia(dir.path(), &["clean", "--dry-run"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("would remove 1 Buildroot build records and 1 kept make directories"),
        "{text}"
    );
    assert!(store.join("buildroot-builds/old.json").is_file());
    let out = gaia(dir.path(), &["clean"]);
    assert!(out.status.success());
    assert!(!store.join("buildroot-builds/old.json").exists());
    assert!(!store.join("buildroot-resume").join(&key).exists());
    let out = gaia(dir.path(), &["clean"]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Buildroot"));
}

#[test]
fn lock_check_names_what_the_lock_lacks() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    // The fixture's lock pins the git source only; the vendor directory is
    // a source too.
    let out = gaia(dir.path(), &["lock", "product.toml", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("not in the lock: hello.vendor"), "{text}");
    let out = gaia(dir.path(), &["lock", "product.toml", "--update", "nope"]);
    assert_eq!(out.status.code(), Some(2));
}

/// Copies `from` into `to`, keeping modes.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&src, &dst);
        } else {
            gaia_store::copy_file(&src, &dst).expect("copy");
        }
    }
}

/// The `key` line `gaia show` prints for an output.
fn shown_key(dir: &Path, output: &str) -> String {
    let out = gaia(dir, &["show", output]);
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .expect("utf-8")
        .lines()
        .find_map(|line| line.split_once(", key ").map(|(_, key)| key.to_string()))
        .expect("a step key")
}

#[test]
fn a_package_is_built_from_component_files_with_its_control_fed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/packages");
    copy_dir(&examples, dir.path());
    let _ = std::fs::remove_file(dir.path().join("gaia.lock"));
    assert!(gaia(dir.path(), &["lock", "product.toml"]).status.success());

    // The control data is a host input, and the plan shows it.
    let out = gaia(dir.path(), &["plan", "product.toml"]);
    let text = String::from_utf8(out.stdout).expect("utf-8");
    for want in [
        "host.robot-status.control -> robot-status::pkg.control",
        "robot-status.control  gaia:package-control  robot-status 1.2.0 aarch64, depends busybox",
        "robot-status.ipk  gaia:artifact",
    ] {
        assert!(text.contains(want), "no `{want}` in:\n{text}");
    }
    let out = gaia(dir.path(), &["plan", "product.toml", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(json["host_inputs"][0]["port"], "robot-status.control");
    assert_eq!(json["host_inputs"][0]["value"]["version"], "1.2.0");

    assert!(
        gaia(dir.path(), &["build", "product.toml"])
            .status
            .success()
    );
    let first = shown_key(dir.path(), "robot-status.ipk");

    // Another version is another step: the fed value is in the key.
    let component = dir.path().join("components/robot-status/component.toml");
    let text = std::fs::read_to_string(&component).expect("read");
    std::fs::write(&component, text.replace("1.2.0", "1.2.1")).expect("write");
    let out = gaia(dir.path(), &["build", "product.toml"]);
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("made")
            || String::from_utf8_lossy(&out.stdout).contains("made"),
        "the package was made again"
    );
    let second = shown_key(dir.path(), "robot-status.ipk");
    assert_ne!(first, second, "a changed [package] kept the key");
}

/// A package's version may be a setting of the image that makes it
/// (`version = "@setting:version@"`), here a recipe parameter that sets no
/// stage port: so it moves with the build, and is in the package's key. A
/// setting that is not given, or that the recipe does not have, is refused.
#[test]
fn a_package_takes_its_version_from_its_images_setting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/packages");
    copy_dir(&examples, dir.path());
    let recipe = dir.path().join("recipes/ipk.toml");
    let text = std::fs::read_to_string(&recipe).expect("read");
    std::fs::write(
        &recipe,
        format!("{text}\n[parameters.version]\ntype = \"string\"\ndescription = \"The package's version.\"\nsets = []\n"),
    )
    .expect("write");
    let component = dir.path().join("components/robot-status/component.toml");
    let text = std::fs::read_to_string(&component).expect("read");
    std::fs::write(
        &component,
        text.replace("version = \"1.2.0\"", "version = \"@setting:version@\""),
    )
    .expect("write");
    let _ = std::fs::remove_file(dir.path().join("gaia.lock"));
    assert!(gaia(dir.path(), &["lock", "product.toml"]).status.success());

    let version = |given: &str| -> String {
        let setting = format!("robot-status.version={given}");
        let out = gaia(
            dir.path(),
            &["plan", "product.toml", "--json", "--setting", &setting],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        assert_eq!(json["host_inputs"][0]["port"], "robot-status.control");
        json["host_inputs"][0]["value"]["version"]
            .as_str()
            .expect("a version")
            .to_string()
    };
    assert_eq!(
        version("2026.1.0-dev.7+822f8609"),
        "2026.1.0-dev.7+822f8609"
    );

    let build = |given: &str| -> String {
        let setting = format!("robot-status.version={given}");
        let out = gaia(
            dir.path(),
            &["build", "product.toml", "--setting", &setting],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        shown_key(dir.path(), "robot-status.ipk")
    };
    let first = build("2026.1.0-dev.7+822f8609");
    let second = build("2026.1.0-dev.8+9a1b2c3d");
    assert_ne!(first, second, "a new version kept the package's key");

    let refused = |args: &[&str]| {
        let mut all = vec!["plan", "product.toml"];
        all.extend_from_slice(args);
        let out = gaia(dir.path(), &all);
        assert_eq!(out.status.code(), Some(2), "{args:?} was not refused");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = refused(&[]);
    assert!(
        err.contains(
            "parameters.version: recipe ipk: missing; it has no default and wants a string"
        ),
        "{err}"
    );
    std::fs::write(
        &component,
        text.replace("version = \"1.2.0\"", "version = \"@setting:release@\""),
    )
    .expect("write");
    let err = refused(&["--setting", "robot-status.version=1"]);
    assert!(
        err.contains("package.version")
            && err.contains("@setting:release@: the image robot-status's recipe ipk has no parameter `release`; its parameters are version"),
        "{err}"
    );
}

/// A build's record says where it came from: the command, the product's
/// repository and its HEAD (dirty when a tracked file changed), and the lock
/// by digest; `gaia show` prints it.
#[test]
fn a_build_records_where_it_came_from() {
    let dir = tempfile::tempdir().expect("tempdir");
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/packages");
    copy_dir(&examples, dir.path());
    let _ = std::fs::remove_file(dir.path().join("gaia.lock"));
    assert!(gaia(dir.path(), &["lock", "product.toml"]).status.success());
    let git = |args: &[&str]| {
        Command::new("git")
            .args([
                "-c",
                "user.name=gaia",
                "-c",
                "user.email=gaia@example.invalid",
            ])
            .args(args)
            .current_dir(dir.path())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let Some(_) = git(&["init", "-q"]) else {
        println!("git is not available; provenance not compared");
        return;
    };
    std::fs::write(dir.path().join(".gitignore"), "store/\nruns/\n").expect("ignore");
    git(&["add", "-A"]).expect("add");
    git(&["commit", "-q", "-m", "product"]).expect("commit");
    let head = git(&["rev-parse", "HEAD"]).expect("head");

    let latest = |dir: &Path| -> serde_json::Value {
        let runs = dir.join("runs");
        let mut names: Vec<_> = std::fs::read_dir(&runs)
            .expect("runs")
            .flatten()
            .map(|e| e.path())
            .collect();
        names.sort();
        serde_json::from_slice(&std::fs::read(names.last().expect("a record")).expect("read"))
            .expect("json")
    };
    let out = gaia(dir.path(), &["build", "product.toml", "--jobs", "2"]);
    assert!(out.status.success());
    let run = latest(dir.path());
    let p = &run["provenance"];
    assert_eq!(p["command"][1], "build", "{p}");
    assert_eq!(p["command"][2], "product.toml", "{p}");
    assert_eq!(p["product_repo"]["head"], head.as_str(), "{p}");
    assert_eq!(p["product_repo"]["dirty"], false, "{p}");
    let lock = std::fs::read(dir.path().join("gaia.lock")).expect("lock");
    let digest = format!("sha256:{}", gaia_store::Digest::of_bytes(&lock).hex());
    assert_eq!(p["lock"]["digest"], digest.as_str(), "{p}");
    assert!(
        p["gaia"].as_str().is_some_and(|g| g.starts_with("gaia ")),
        "{p}"
    );

    let out = gaia(dir.path(), &["show", "robot-status.ipk"]);
    let text = String::from_utf8(out.stdout).expect("utf-8");
    for want in [
        format!(
            "product repo {}",
            dir.path().canonicalize().expect("dir").display()
        ),
        format!("at {head}"),
        "command ".to_string(),
        format!("lock    {}", dir.path().join("gaia.lock").display()),
    ] {
        assert!(text.contains(&want), "no `{want}` in:\n{text}");
    }

    // A tracked file changed: the record says dirty.
    let readme = dir.path().join("product.toml");
    let text = std::fs::read_to_string(&readme).expect("read");
    std::fs::write(&readme, format!("{text}\n# a note\n")).expect("write");
    assert!(
        gaia(dir.path(), &["build", "product.toml"])
            .status
            .success()
    );
    assert_eq!(
        latest(dir.path())["provenance"]["product_repo"]["dirty"],
        true
    );
}

/// An extending product's run record and `gaia show` also capture each extended
/// base product's description digest and git repo HEAD / dirty state.
#[test]
fn an_extending_build_records_base_product_provenance() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("base");
    let app = dir.path().join("app");
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/packages");
    copy_dir(&examples, &base);
    let _ = std::fs::remove_file(base.join("gaia.lock"));
    let git = |cwd: &Path, args: &[&str]| {
        Command::new("git")
            .args([
                "-c",
                "user.name=gaia",
                "-c",
                "user.email=gaia@example.invalid",
            ])
            .args(args)
            .current_dir(cwd)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let Some(_) = git(&base, &["init", "-q"]) else {
        println!("git is not available; provenance not compared");
        return;
    };
    git(&base, &["add", "-A"]).expect("add base");
    git(&base, &["commit", "-q", "-m", "base"]).expect("commit base");
    let base_head = git(&base, &["rev-parse", "HEAD"]).expect("base head");

    write(
        &app.join("product.toml"),
        "version = 1\nextends = \"../base/product.toml\"\nname = \"app-status\"\n",
    );
    assert!(
        gaia(&app, &["lock", "product.toml"]).status.success(),
        "lock"
    );
    let out = gaia(
        &app,
        &[
            "build",
            "product.toml",
            "--recipes",
            "../base/recipes",
            "--jobs",
            "2",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let latest = |dir: &Path| -> serde_json::Value {
        let mut names: Vec<_> = std::fs::read_dir(dir.join("runs"))
            .expect("runs")
            .flatten()
            .map(|e| e.path())
            .collect();
        names.sort();
        serde_json::from_slice(&std::fs::read(names.last().expect("a record")).expect("read"))
            .expect("json")
    };
    let run = latest(&app);
    let ext = &run["provenance"]["extends"][0];
    assert_eq!(ext["name"], "robot-status", "{ext}");
    assert!(
        ext["digest"]
            .as_str()
            .is_some_and(|d| d.starts_with("sha256:")),
        "{ext}"
    );
    assert_eq!(ext["repo"]["head"], base_head.as_str(), "{ext}");
    assert_eq!(ext["repo"]["dirty"], false, "{ext}");

    let shown = gaia(&app, &["show", "robot-status.ipk"]);
    assert!(shown.status.success());
    let text = String::from_utf8(shown.stdout).expect("utf-8");
    assert!(
        text.contains("extends robot-status ") && text.contains(&format!("at {base_head})")),
        "missing base provenance in:\n{text}"
    );

    // Dirty a tracked file in the extended base repo and rebuild.
    let base_product = base.join("product.toml");
    let original = std::fs::read_to_string(&base_product).expect("read");
    std::fs::write(&base_product, format!("{original}\n# local tweak\n")).expect("dirty");
    assert!(gaia(&app, &["lock", "product.toml"]).status.success());
    assert!(
        gaia(
            &app,
            &["build", "product.toml", "--recipes", "../base/recipes"]
        )
        .status
        .success()
    );
    assert_eq!(
        latest(&app)["provenance"]["extends"][0]["repo"]["dirty"],
        true
    );
    let shown_dirty =
        String::from_utf8(gaia(&app, &["show", "robot-status.ipk"]).stdout).expect("utf-8");
    assert!(
        shown_dirty.contains("(dirty: tracked files changed)"),
        "missing dirty marker in:\n{shown_dirty}"
    );
}

/// The commit part of a `gaia <version> (<commit>)` line, or `None` when the
/// line is not that shape: a 40-hex commit with an optional `-dirty`,
/// `unknown`, or `gate` (what the gate builds with).
fn version_commit(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("gaia ")?;
    let (version, rest) = rest.split_once(" (")?;
    if version.is_empty() || version.contains(char::is_whitespace) {
        return None;
    }
    let commit = rest.strip_suffix(')')?;
    if commit == "unknown" || commit == "gate" {
        return Some(commit);
    }
    let hex = commit.strip_suffix("-dirty").unwrap_or(commit);
    let hex_ok = hex.len() == 40
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    hex_ok.then_some(commit)
}

#[test]
fn version_prints_one_line_with_the_build_commit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prefix = format!("gaia {} (", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let out = gaia(dir.path(), &[flag]);
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).expect("utf-8");
        assert_eq!(text.lines().count(), 1, "not one line: {text:?}");
        let line = text.strip_suffix('\n').expect("ends with a newline");
        assert!(line.starts_with(&prefix), "no `{prefix}` in {line:?}");
        assert!(version_commit(line).is_some(), "bad version line: {line:?}");
    }
}

/// The build script, as a module: what it records for a build.
#[allow(dead_code)]
#[path = "../../build.rs"]
mod build_script;

#[test]
fn version_commit_is_what_the_build_script_recorded() {
    // The test binary and `gaia` come from one build of this package: the
    // same build script run, the same recorded commit.
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .arg("--version")
        .output()
        .expect("runs");
    let text = String::from_utf8(out.stdout).expect("utf-8");
    let line = text.strip_suffix('\n').expect("ends with a newline");
    assert_eq!(
        version_commit(line).expect("version line"),
        env!("GAIA_COMMIT"),
        "{line}"
    );
}

#[test]
fn a_build_outside_the_gate_records_the_head_it_is_built_from() {
    // Without GAIA_COMMIT (a shipped or a release build, `cargo install`):
    // the checkout's HEAD, `-dirty` when a tracked file is changed. With
    // the gate's value: that value.
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(manifest)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let Some(head) = git(&["rev-parse", "HEAD"]) else {
        println!(
            "git is not available in {}; commit not compared",
            manifest.display()
        );
        return;
    };
    let dirty = !git(&["status", "--porcelain", "--untracked-files=no"])
        .expect("status")
        .is_empty();
    let real = if dirty { format!("{head}-dirty") } else { head };
    for given in [None, Some(String::new())] {
        assert_eq!(
            build_script::commit(manifest, given.clone()),
            real,
            "{given:?}"
        );
    }
    assert_eq!(build_script::commit(manifest, Some("gate".into())), "gate");
}

/// The tarball recipe with a compression stage: `level` has no default,
/// `threads` has one, `tags` is a list.
fn product_with_parameters(dir: &Path) {
    product(dir);
    write(
        &dir.join("recipes/tarball.toml"),
        "version = 1\nname = \"tarball\"\n[stages]\ntar = \"gaia.compress.tar\"\npack = \"gaia.compress.zstd\"\n[[connects]]\nfrom = \"tar.archive\"\nto = \"pack.artifact\"\n[inputs]\nbuild = [\"tar.tree\"]\n[outputs]\ntar = \"pack.compressed\"\n[parameters.level]\ntype = \"int\"\nsets = [\"pack.level\"]\n[parameters.threads]\ntype = \"int\"\ndefault = 1\nsets = [\"pack.threads\"]\n",
    );
}

/// The constant the node labelled `label` has on `input`, in the plan's
/// graph.
fn constant(json: &serde_json::Value, label: &str, input: &str) -> serde_json::Value {
    let nodes = json["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let node = nodes
        .iter()
        .find(|node| node["label"] == label)
        .unwrap_or_else(|| panic!("no node {label}"));
    node["consts"][input]["value"].clone()
}

#[test]
fn a_setting_gives_what_the_product_leaves_unset() {
    let dir = tempfile::tempdir().expect("tempdir");
    product_with_parameters(dir.path());
    // Unset, and no default: plan names it.
    let out = gaia(dir.path(), &["plan", "product.toml"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("parameters.level: recipe tarball: missing"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = gaia(
        dir.path(),
        &["plan", "product.toml", "--json", "--setting", "a.level=7"],
    );
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(constant(&json, "a::pack", "level"), 7);
    assert_eq!(constant(&json, "a::pack", "threads"), 1);

    let refused = |args: &[&str]| {
        let mut all = vec!["plan", "product.toml"];
        all.extend_from_slice(args);
        let out = gaia(dir.path(), &all);
        assert_eq!(out.status.code(), Some(2), "{args:?} was not refused");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = refused(&["--setting", "a.level=7", "--setting", "b.level=7"]);
    assert!(
        err.contains("--setting b.level=7: product.toml has no image `b`; its images are a"),
        "{err}"
    );
    let err = refused(&["--setting", "a.levle=7"]);
    assert!(
        err.contains("--setting a.levle=7: recipe tarball declares no parameter `levle`; its parameters are level, threads"),
        "{err}"
    );
    let err = refused(&["--setting", "a.level=high"]);
    assert!(
        err.contains("--setting a.level=high: recipe tarball's `level` wants an int, not `high`"),
        "{err}"
    );
    // One the product sets is the product's.
    let text = std::fs::read_to_string(dir.path().join("product.toml")).expect("read");
    std::fs::write(
        dir.path().join("product.toml"),
        format!("{text}[images.settings]\nlevel = 3\n"),
    )
    .expect("write");
    assert!(gaia(dir.path(), &["plan", "product.toml"]).status.success());
    let err = refused(&["--setting", "a.level=7"]);
    assert!(
        err.contains(
            "--setting a.level=7: product.toml already sets it (images[0].settings.level)"
        ),
        "{err}"
    );
}

/// `@setting:<name>@` in a build's `env` is the setting of the image the
/// component is built for: the product's, `--setting`'s, or the recipe's
/// default. It is in the build's `env` input, so in its step's key; images
/// that build the component once must agree on it.
#[test]
fn a_build_takes_a_setting_of_its_image_into_its_env() {
    let dir = tempfile::tempdir().expect("tempdir");
    product_with_parameters(dir.path());
    let component = dir.path().join("components/hello/component.toml");
    let text = std::fs::read_to_string(&component).expect("read");
    let with_env = |env: &str| {
        std::fs::write(&component, format!("{text}[build.env]\n{env}\n")).expect("write")
    };
    with_env("APP_VERSION = \"v@setting:level@ t@setting:threads@\"");
    let plan = |args: &[&str]| {
        let mut all = vec!["plan", "product.toml", "--json"];
        all.extend_from_slice(args);
        let out = gaia(dir.path(), &all);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        let env = constant(&json, "hello.build", "env");
        let env = env.as_str().expect("an env").to_string();
        env.lines()
            .find(|line| line.starts_with("APP_VERSION="))
            .unwrap_or_else(|| panic!("no APP_VERSION in {env}"))
            .to_string()
    };
    assert_eq!(plan(&["--setting", "a.level=7"]), "APP_VERSION=v7 t1");
    assert_eq!(plan(&["--setting", "a.level=8"]), "APP_VERSION=v8 t1");

    let refused = |args: &[&str]| {
        let mut all = vec!["plan", "product.toml"];
        all.extend_from_slice(args);
        let out = gaia(dir.path(), &all);
        assert_eq!(out.status.code(), Some(2), "{args:?} was not refused");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = refused(&[]);
    assert!(
        err.contains("build.env.APP_VERSION")
            && err.contains(
                "@setting:level@: the image a sets no `level` and its recipe tarball has no default for it"
            ),
        "{err}"
    );
    with_env("APP_VERSION = \"@setting:nope@\"");
    let err = refused(&["--setting", "a.level=7"]);
    assert!(
        err.contains("@setting:nope@: no image that builds hello for the board pc has a recipe with the parameter `nope`; they are a (tarball)"),
        "{err}"
    );
    with_env("APP_VERSION = \"@setting:level\"");
    let err = refused(&["--setting", "a.level=7"]);
    assert!(err.contains("`@setting:` has no closing `@`"), "{err}");

    // Two images build it once for the board: they give one value.
    with_env("APP_VERSION = \"@setting:level@\"");
    let product = dir.path().join("product.toml");
    let text = std::fs::read_to_string(&product).expect("read");
    std::fs::write(
        &product,
        format!("{text}[[images]]\nname = \"b\"\nboard = \"boards/pc/board.toml\"\ncomponents = [\"hello\"]\nrecipe = \"tarball\"\n[images.settings]\nlevel = 8\n"),
    )
    .expect("write");
    assert_eq!(plan(&["--setting", "a.level=8"]), "APP_VERSION=8");
    let err = refused(&["--setting", "a.level=7"]);
    assert!(
        err.contains("@setting:level@ is `7` in the image a and `8` in the image b, which build hello for the board pc once: give them one value"),
        "{err}"
    );
    // An image whose recipe has no such parameter does not take part.
    write(
        &dir.path().join("recipes/plain.toml"),
        "version = 1\nname = \"plain\"\n[stages]\ntar = \"gaia.compress.tar\"\n[inputs]\nbuild = [\"tar.tree\"]\n[outputs]\ntar = \"tar.archive\"\n",
    );
    let text = std::fs::read_to_string(&product).expect("read");
    std::fs::write(
        &product,
        format!("{text}[[images]]\nname = \"c\"\nboard = \"boards/pc/board.toml\"\ncomponents = [\"hello\"]\nrecipe = \"plain\"\n"),
    )
    .expect("write");
    assert_eq!(plan(&["--setting", "a.level=8"]), "APP_VERSION=8");
}

/// A Rust build takes a git source's locked commit under a name of its own:
/// `@source-rev:<source>@` in its `env` is the lock's 40 hex digits, in the
/// build step's `env` input (so its key), beside `GAIA_SOURCE_REV_<NAME>`.
#[test]
fn a_rust_build_takes_its_sources_locked_commit_by_a_name_of_its_own() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    let component = dir.path().join("components/hello/component.toml");
    let text = std::fs::read_to_string(&component).expect("read");
    std::fs::write(
        &component,
        format!("{text}[build.env]\nLEMNOS_SOURCE_REV = \"@source-rev:src@\"\n"),
    )
    .expect("write");
    let out = gaia(dir.path(), &["plan", "product.toml", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let env = constant(&json, "hello.build", "env");
    let lines: Vec<&str> = env.as_str().expect("an env").lines().collect();
    assert_eq!(COMMIT.len(), 40);
    assert!(
        lines.contains(&format!("LEMNOS_SOURCE_REV={COMMIT}").as_str()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&format!("GAIA_SOURCE_REV_SRC={COMMIT}").as_str()),
        "{lines:?}"
    );
}

/// `keep_setid` reaches every EROFS stage of the image's recipe, as one
/// string of paths; a recipe with none, and a path that is not one, are
/// refused by key.
#[test]
fn keep_setid_reaches_the_images_erofs_stages() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    let text = std::fs::read_to_string(dir.path().join("product.toml")).expect("read");
    let with = |keep: &str| {
        std::fs::write(
            dir.path().join("product.toml"),
            text.replace(
                "recipe = \"tarball\"\n",
                &format!("recipe = \"tarball\"\nkeep_setid = {keep}\n"),
            ),
        )
        .expect("write");
    };
    with("[\"/bin/busybox\", \"/usr/bin/su\"]");
    let out = gaia(dir.path(), &["plan", "product.toml"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("images[0].keep_setid: recipe tarball makes no EROFS root"),
        "{err}"
    );

    write(
        &dir.path().join("recipes/tarball.toml"),
        "version = 1\nname = \"tarball\"\n[stages]\nfs = \"gaia.fs.erofs\"\n[inputs]\nbuild = [\"fs.tree\"]\n[outputs]\nroot = \"fs.image\"\n[consts]\n\"fs.compression\" = \"none\"\n\"fs.level\" = 0\n",
    );
    let out = gaia(dir.path(), &["plan", "product.toml", "--json"]);
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(
        constant(&json, "a::fs", "keep_setid"),
        "/bin/busybox /usr/bin/su"
    );

    for (keep, why) in [
        ("[\"bin/busybox\"]", "`bin/busybox` is not an absolute path"),
        ("[\"/bin/a b\"]", "has whitespace"),
        ("[\"/bin/../su\"]", "has a `.` or `..` part"),
        ("[\"/bin/su\", \"/bin/su\"]", "is listed twice"),
    ] {
        with(keep);
        let out = gaia(dir.path(), &["plan", "product.toml"]);
        assert_eq!(out.status.code(), Some(2), "{keep}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("images[0].keep_setid["), "{err}");
        assert!(err.contains(why), "{keep}: {err}");
    }
}

/// `--dev-reuse` makes an EROFS image that stays on the bench with lz4hc,
/// and the plan shows it: the graph a dev build would run, with a line
/// naming the step. Without the flag the recipe's own compression stands.
#[test]
fn a_dev_plan_makes_the_bench_erofs_with_lz4hc() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    write(
        &dir.path().join("recipes/tarball.toml"),
        "version = 1\nname = \"tarball\"\n[stages]\nfs = \"gaia.fs.erofs\"\n[inputs]\nbuild = [\"fs.tree\"]\n[outputs]\nroot = \"fs.image\"\n[consts]\n\"fs.compression\" = \"lzma\"\n\"fs.level\" = 6\n\"fs.dictsize\" = 2097152\n\"fs.fragments\" = true\n\"fs.ztailpacking\" = true\n",
    );
    let plan = |args: &[&str]| {
        let out = gaia(dir.path(), args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };
    let json = |args: &[&str]| -> serde_json::Value {
        serde_json::from_slice(&plan(args).stdout).expect("json")
    };
    let release = json(&["plan", "product.toml", "--json"]);
    assert_eq!(constant(&release, "a::fs", "compression"), "lzma");
    assert_eq!(constant(&release, "a::fs", "dictsize"), 2097152);
    let dev = json(&["plan", "product.toml", "--json", "--dev-reuse"]);
    assert_eq!(constant(&dev, "a::fs", "compression"), "lz4hc");
    assert_eq!(constant(&dev, "a::fs", "level"), 0);
    assert_eq!(constant(&dev, "a::fs", "dictsize"), serde_json::Value::Null);
    assert_eq!(
        constant(&dev, "a::fs", "fragments"),
        serde_json::Value::Null
    );
    assert_eq!(constant(&dev, "a::fs", "ztailpacking"), true);
    let text = String::from_utf8_lossy(&plan(&["plan", "product.toml", "--dev-reuse"]).stdout)
        .into_owned();
    assert!(
        text.contains("dev erofs: a::fs is made with lz4hc"),
        "{text}"
    );
}

#[test]
fn a_make_build_takes_its_other_sources_by_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    write(
        &dir.path().join("components/hello/component.toml"),
        "version = 1\nname = \"hello\"\n[sources.build]\npath = \"build\"\n[sources.lib]\npath = \"lib\"\n[sources.vendor]\npath = \"vendor\"\n[sources.root]\nimage = \"docker.io/library/debian:trixie-slim\"\n[build]\nbuilder = \"make\"\nsource = \"build\"\n",
    );
    write(
        &dir.path().join("components/hello/build/Makefile"),
        "all:\n",
    );
    write(&dir.path().join("components/hello/lib/a.c"), "\n");
    let out = gaia(dir.path(), &["plan", "product.toml"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for line in [
        "hello.build.tree -> hello.build.source",
        "hello.root.rootfs -> hello.build.root",
        // Every other source, in name order; the image is the root, not a source.
        "hello.lib.tree -> hello.build.deps0",
        "hello.vendor.tree -> hello.build.deps1",
    ] {
        assert!(text.contains(line), "no line {line:?}:\n{text}");
    }
    assert!(
        !text.contains("hello.root.rootfs -> hello.build.deps"),
        "{text}"
    );
    assert!(!text.contains("deps2"), "{text}");
}

/// `gaia store verify` on a store with one file and one tree: a clean store
/// exits 0; an object whose content was rewritten, with its size and
/// modification time put back, exits 2 and names its path; `--fix` removes
/// it and the next run is clean again.
#[test]
fn store_verify_names_an_edited_object_and_fix_removes_it() {
    use std::os::unix::fs::FileExt as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let store_dir = dir.path().join("store");
    let store = gaia_store::Store::open(&store_dir).expect("store");
    let file = dir.path().join("file");
    write(&file, "original");
    let object = store.put_file(&file).expect("put");
    let src = dir.path().join("src");
    write(&src.join("sub/f"), "content");
    let tree = store.put_tree(&src).expect("put");
    let verify = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(["store", "verify", "--store"])
            .arg(&store_dir)
            .args(extra)
            .output()
            .expect("run")
    };
    let clean = verify(&[]);
    assert_eq!(
        clean.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&clean.stdout)
    );

    // Same length, mtime put back: the edit a size-and-mtime check cannot see.
    let path = store.path(&object);
    let before = std::fs::metadata(&path)
        .expect("meta")
        .modified()
        .expect("mtime");
    let handle = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open");
    handle.write_all_at(b"tampere", 0).expect("write");
    handle
        .set_times(std::fs::FileTimes::new().set_modified(before))
        .expect("mtime back");
    let edited = verify(&[]);
    let report = String::from_utf8_lossy(&edited.stdout).into_owned();
    assert_eq!(edited.status.code(), Some(2), "{report}");
    assert!(
        report.contains(&format!("bad  {}", path.display())),
        "{report}"
    );
    assert!(report.contains("1 do not match"), "{report}");

    let fixed = verify(&["--fix"]);
    assert_eq!(
        fixed.status.code(),
        Some(2),
        "a mismatch exits 2, fixed or not"
    );
    assert!(!path.exists(), "--fix removed it");
    assert!(store.path(&tree).is_dir(), "a clean object stays");
    assert_eq!(
        verify(&[]).status.code(),
        Some(0),
        "the store is clean again"
    );
}

/// A Rust toolchain from the build machine is not taken: `--tool toolchain`
/// is refused, and says where the toolchain comes from instead.
#[test]
fn a_toolchain_tool_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    let out = gaia(
        dir.path(),
        &["plan", "product.toml", "--tool", "toolchain=/opt/rust"],
    );
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("--tool toolchain: a Rust build takes its toolchain from its component's `[sources.toolchain]`"),
        "{err}"
    );
}

/// A Rust build's `env` input: each git source's locked commit as
/// `GAIA_SOURCE_REV_<NAME>`, and `@source-rev:<name>@` in the build's own
/// `env` as that commit. A path or image source has no variable.
#[test]
fn a_rust_build_gets_each_git_sources_locked_commit() {
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path());
    let file = dir.path().join("components/hello/component.toml");
    let text = std::fs::read_to_string(&file).expect("read");
    write(
        &file,
        &text.replace(
            "source = \"src\"\n[build.settings]",
            "source = \"src\"\nenv = { HELLO_REV = \"v=@source-rev:src@\" }\n[build.settings]",
        ),
    );
    let out = gaia(dir.path(), &["plan", "product.toml", "--json"]);
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let node = json["graph"]["graph"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["id"] == "gaia.build.rust")
        .expect("the rust build");
    let env = node["consts"]["env"]["value"]
        .as_str()
        .expect("env")
        .to_string();
    assert!(
        env.contains(&format!("GAIA_SOURCE_REV_SRC={COMMIT}\n")),
        "the locked commit: {env}"
    );
    assert!(
        env.contains(&format!("HELLO_REV=v={COMMIT}\n")),
        "the token, expanded: {env}"
    );
    for none in [
        "GAIA_SOURCE_REV_VENDOR",
        "GAIA_SOURCE_REV_ROOT",
        "GAIA_SOURCE_REV_TOOLCHAIN",
    ] {
        assert!(
            !env.contains(none),
            "a source that is not git has no {none}: {env}"
        );
    }
}
