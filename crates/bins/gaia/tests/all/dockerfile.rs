//! A component whose build root is built from a Dockerfile in its own
//! repository: `gaia lock` records the build inputs' digest asking no
//! registry, `--check` and `gaia plan` refuse inputs changed since, and the
//! plan builds the root with `gaia.source.dockerfile`.

use crate::extends::{component_lock, gaia, write};
use crate::recipes::repo;
use std::path::Path;

const PINNED: &str =
    "debian:trixie@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2";

/// A product, its component's root built from `docker/build/Dockerfile`,
/// and a lock of everything but that root, all in a checkout under `root`.
fn fixture(root: &Path) {
    let examples = repo().join("examples");
    std::fs::create_dir_all(root.join(".git")).expect("mkdir");
    let board =
        std::fs::read_to_string(examples.join("boards/generic-test/board.toml")).expect("board");
    let component = std::fs::read_to_string(examples.join("components/test-tree/component.toml"))
        .expect("component");
    let image = "image = \"docker.io/library/debian:trixie-slim\"";
    assert!(component.contains(image), "the test component's root");
    write(&root.join("boards/generic-test/board.toml"), &board);
    write(
        &root.join("components/test-tree/component.toml"),
        &component.replace(
            image,
            "image = { dockerfile = \"docker/build/Dockerfile\", args = { RUST = \"1.99.0\" } }",
        ),
    );
    write(
        &root.join("components/test-tree/docker/build/Dockerfile"),
        &format!("FROM {PINNED}\nCOPY packages /packages\nRUN cat /packages\n"),
    );
    write(
        &root.join("components/test-tree/docker/build/packages"),
        "build-essential\n",
    );
    // The component's vendored path source, which the lock hashes.
    write(
        &root.join("components/test-tree/vendor/README"),
        "vendored\n",
    );
    write(
        &root.join("product.toml"),
        "version = 1\nname = \"p\"\n[components]\ntest-tree = \"components/test-tree/component.toml\"\n\n[[images]]\nname = \"data\"\nboard = \"boards/generic-test/board.toml\"\ndata = [\"test-tree\"]\nrecipe = \"data-ext4\"\n",
    );
    let lock = component_lock("test-tree");
    let start = lock.find("[source.\"test-tree.root\"]").expect("root");
    let end = start
        + lock[start..]
            .find("[source.\"test-tree.toolchain")
            .expect("toolchain");
    write(
        &root.join("gaia.lock"),
        &format!("version = 1\n\n{}{}", &lock[..start], &lock[end..]),
    );
}

const NO_TOOL: &str = "/nonexistent/gaia-test-tool";

fn lock(dir: &Path, extra: &[&str]) -> std::process::Output {
    let mut args = vec![
        "lock",
        "product.toml",
        "--tool",
        "git=/nonexistent/gaia-test-tool",
        "--tool",
        "curl=/nonexistent/gaia-test-tool",
    ];
    args.extend(extra);
    gaia(dir, &args)
}

#[test]
fn a_dockerfile_root_is_locked_by_its_inputs_and_planned_as_a_build() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fixture(root);
    assert!(NO_TOOL.starts_with("/nonexistent"));

    // Locked with no git, no curl and no registry.
    let out = lock(root, &[]);
    let said =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    assert!(
        said.contains("+ test-tree.root  dockerfile  sha256:"),
        "{said}"
    );
    let text = std::fs::read_to_string(root.join("gaia.lock")).expect("lock");
    assert!(
        text.contains(
            "[source.\"test-tree.root\"]\nkind = \"dockerfile\"\npath = \"components/test-tree/docker/build/Dockerfile\"\n"
        ),
        "{text}"
    );
    assert!(lock(root, &["--check"]).status.success());

    let plan = gaia(root, &["plan", "product.toml"]);
    let text = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(
        text.lines()
            .any(|line| line.contains("test-tree.root") && line.contains("gaia.source.dockerfile")),
        "{text}"
    );
    assert!(
        text.contains("test-tree.root.rootfs -> test-tree.build.root"),
        "{text}"
    );

    // A context file changes: the lock is stale until locked again.
    write(
        &root.join("components/test-tree/docker/build/packages"),
        "build-essential\ncurl\n",
    );
    let check = lock(root, &["--check"]);
    let said = String::from_utf8_lossy(&check.stderr);
    assert_eq!(check.status.code(), Some(1), "{said}");
    assert!(said.contains("test-tree.root"), "{said}");
    let plan = gaia(root, &["plan", "product.toml"]);
    let said = String::from_utf8_lossy(&plan.stderr);
    assert!(!plan.status.success());
    assert!(
        said.contains("sources.root.image") && said.contains("run `gaia lock`"),
        "{said}"
    );
    let out = lock(root, &[]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("~ test-tree.root"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(gaia(root, &["plan", "product.toml"]).status.success());

    // An unpinned FROM fails `gaia validate`, naming the Dockerfile's line.
    write(
        &root.join("components/test-tree/docker/build/Dockerfile"),
        "FROM debian:trixie\n",
    );
    let out = gaia(root, &["validate", "components/test-tree/component.toml"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        said.contains("docker/build/Dockerfile:1: `FROM debian:trixie` is not pinned"),
        "{said}"
    );
}

/// podman, or `None` (a skip) where it is not installed and
/// `GAIA_REQUIRE_TOOLS` is not set.
fn podman() -> Option<&'static str> {
    let found = ["/usr/bin/podman", "/usr/local/bin/podman"]
        .into_iter()
        .find(|p| Path::new(p).exists());
    if found.is_none() {
        assert!(
            std::env::var_os("GAIA_REQUIRE_TOOLS").is_none(),
            "GAIA_REQUIRE_TOOLS is set, and podman is missing"
        );
        println!("SKIPPED: podman is not installed");
    }
    found
}

/// A checkout under `root`: an app product in `products/app` extending
/// `products/base`, whose component `c` (in `components/c`) has its root
/// built from the checkout's `docker/build/Dockerfile` with the context
/// `docker/build`, both written relative to the component's file
/// (`../../docker/build`).
fn nested(root: &Path) {
    std::fs::create_dir_all(root.join(".git")).expect("mkdir");
    write(
        &root.join("boards/pc/board.toml"),
        "version = 1\nname = \"pc\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    write(
        &root.join("components/c/component.toml"),
        "version = 1\nname = \"c\"\n[sources.src]\npath = \"src\"\n[sources.root]\nimage = { dockerfile = \"../../docker/build/Dockerfile\", context = \"../../docker/build\" }\n[build]\nbuilder = \"make\"\nsource = \"src\"\n",
    );
    write(&root.join("components/c/src/Makefile"), "all:\n");
    write(
        &root.join("docker/build/Dockerfile"),
        "FROM scratch\nCOPY hello /etc/hello\n",
    );
    write(&root.join("docker/build/hello"), "hello\n");
    write(
        &root.join("recipes/tarball.toml"),
        "version = 1\nname = \"tarball\"\n[stages]\ntar = \"gaia.compress.tar\"\n[inputs]\nbuild = [\"tar.tree\"]\n[outputs]\ntar = \"tar.archive\"\n",
    );
    write(
        &root.join("products/base/product.toml"),
        "version = 1\nname = \"base\"\n[components]\nc = \"../../components/c/component.toml\"\n[[images]]\nname = \"a\"\nboard = \"../../boards/pc/board.toml\"\ncomponents = [\"c\"]\nrecipe = \"tarball\"\n",
    );
    write(
        &root.join("products/app/product.toml"),
        "version = 1\nextends = \"../base/product.toml\"\nname = \"app\"\n",
    );
    write(&root.join("products/app/gaia.lock"), "version = 1\n");
}

/// A relative context and Dockerfile resolve from the file that writes
/// them, wherever gaia runs and through `extends`: podman is given them
/// where they are (it runs in the step's own directory), the lock records
/// them relative to the lock, and the inputs' digest is the same from a
/// checkout somewhere else.
#[test]
fn a_relative_context_is_found_from_its_file_through_extends() {
    let Some(_) = podman() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("checkout");
    nested(&root);
    // Run from the checkout's parent, the product named through it.
    let product = "checkout/products/app/product.toml";
    let out = gaia(dir.path(), &["lock", product]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lock = std::fs::read_to_string(root.join("products/app/gaia.lock")).expect("lock");
    assert!(
        lock.contains("path = \"../../docker/build/Dockerfile\""),
        "relative to the lock: {lock}"
    );
    assert!(
        !lock.contains(&root.display().to_string()),
        "no machine path: {lock}"
    );

    let out = gaia(
        dir.path(),
        &[
            "build",
            product,
            "--recipes",
            "checkout/recipes",
            "--until",
            "c.root",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The same checkout elsewhere: the same lock.
    let moved = dir.path().join("elsewhere/deeper/checkout");
    std::fs::create_dir_all(moved.parent().expect("parent")).expect("mkdir");
    std::fs::rename(&root, &moved).expect("move");
    let product = "products/app/product.toml";
    let out = gaia(&moved, &["lock", product, "--check"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = gaia(&moved, &["lock", product]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(moved.join("products/app/gaia.lock")).expect("lock"),
        lock
    );
}

/// A make build's root built from a Dockerfile whose image sets `PATH`
/// (`ENV PATH=/opt/tools/bin:…`) to reach a tool outside `/usr/bin`: the
/// Makefile finds it there. The image is made `FROM scratch` of this
/// machine's make and shell, so no registry is asked.
#[test]
fn a_make_build_takes_path_from_its_images_config() {
    let Some(_) = podman() else {
        return;
    };
    if !crate::prefetch::available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("checkout");
    std::fs::create_dir_all(root.join(".git")).expect("mkdir");
    write(
        &root.join("boards/pc/board.toml"),
        "version = 1\nname = \"pc\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    let context = root.join("components/c/docker/build");
    crate::prefetch::make_root(&context.join("root"));
    write(
        &context.join("root/opt/tools/bin/greet"),
        "#!/bin/sh\necho hello from the image PATH\n",
    );
    std::fs::set_permissions(
        context.join("root/opt/tools/bin/greet"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .expect("chmod");
    write(
        &context.join("Dockerfile"),
        "FROM scratch\nCOPY root/ /\nENV PATH=/opt/tools/bin:/usr/bin:/bin\nENV GREETING=from-the-image\n",
    );
    write(
        &root.join("components/c/component.toml"),
        "version = 1\nname = \"c\"\n[sources.src]\npath = \"src\"\n[sources.root]\nimage = { dockerfile = \"docker/build/Dockerfile\" }\n[build]\nbuilder = \"make\"\nsource = \"src\"\n",
    );
    write(
        &root.join("components/c/src/Makefile"),
        "all:\n\tmkdir -p $(OUT)\n\tgreet > $(OUT)/greeting\n\techo \"$$PATH $$GREETING\" > $(OUT)/env\n",
    );
    write(
        &root.join("recipes/tarball.toml"),
        "version = 1\nname = \"tarball\"\n[stages]\ntar = \"gaia.compress.tar\"\n[inputs]\nbuild = [\"tar.tree\"]\n[outputs]\ntar = \"tar.archive\"\n",
    );
    write(
        &root.join("product.toml"),
        "version = 1\nname = \"p\"\n[components]\nc = \"components/c/component.toml\"\n[[images]]\nname = \"a\"\nboard = \"boards/pc/board.toml\"\ncomponents = [\"c\"]\nrecipe = \"tarball\"\n",
    );
    write(&root.join("gaia.lock"), "version = 1\n");
    let out = gaia(&root, &["lock", "product.toml"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = gaia(&root, &["build", "product.toml", "--until", "c.build"]);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{err}");
    // What it made, from the run's record.
    let runs = root.join("runs");
    let mut files: Vec<_> = std::fs::read_dir(&runs)
        .expect("runs")
        .map(|e| e.expect("entry").path())
        .collect();
    files.sort();
    let run: serde_json::Value =
        serde_json::from_slice(&std::fs::read(files.last().expect("a run")).expect("read"))
            .expect("json");
    let tree = run["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["step"] == "gaia.build.make")
        .and_then(|step| step["outputs"]["out"].as_str())
        .expect("the make step's tree")
        .to_string();
    let made = gaia_store::Store::open(root.join("store"))
        .expect("store")
        .path(&tree.parse().expect("an object reference"));
    let read = |name: &str| std::fs::read_to_string(made.join(name)).expect(name);
    assert_eq!(read("greeting"), "hello from the image PATH\n");
    assert_eq!(
        read("env"),
        "/opt/tools/bin:/usr/bin:/bin from-the-image\n",
        "the image's Env reaches the Makefile"
    );
}
