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
