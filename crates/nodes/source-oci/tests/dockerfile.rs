//! `gaia.source.dockerfile`: an image built from a Dockerfile with podman,
//! in a store of the step's own, unpacked as a pulled image is; and kept
//! under its inputs' digest, so a second run builds nothing. The Dockerfile
//! starts `FROM scratch`: no registry is asked. Without podman it says
//! SKIPPED, unless `GAIA_REQUIRE_TOOLS=1`, when it fails.

use gaia_source_oci::{DOCKERFILE_NAME, build};
use gaia_step::Ctx;
use gaia_store::Store;
use std::path::{Path, PathBuf};

fn podman() -> Option<String> {
    let found = ["/usr/bin", "/usr/local/bin"]
        .iter()
        .map(|dir| format!("{dir}/podman"))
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

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// Runs the node; the rootfs and config as stored.
fn run(store: &Path, podman: &str, context: &Path, args: &str) -> (PathBuf, Vec<u8>, String) {
    let digest = format!("sha256:{}", "ab".repeat(32));
    let (tree, config) = build(
        &store.display().to_string(),
        podman,
        &context.join("Dockerfile").display().to_string(),
        &context.display().to_string(),
        args,
        &digest,
        &Ctx::new(),
    )
    .expect("builds");
    let opened = Store::open(store).expect("store");
    let rootfs = opened.path(&tree.object.object_ref().expect("rootfs"));
    let config =
        std::fs::read(opened.path(&config.object.object_ref().expect("config"))).expect("config");
    (rootfs, config, format!("{:?}", tree.object))
}

#[test]
fn an_image_is_built_once_and_kept_under_its_inputs() {
    let Some(podman) = podman() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let context = dir.path().join("context");
    write(
        &context.join("Dockerfile"),
        "FROM scratch\nARG GREETING\nCOPY hello /etc/hello\nCOPY tools/ /usr/bin/\nLABEL greeting=${GREETING}\n",
    );
    write(&context.join("hello"), "hello\n");
    write(&context.join("tools/tool"), "#!/bin/sh\necho tool\n");
    std::fs::set_permissions(
        context.join("tools/tool"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .expect("chmod");
    let store = dir.path().join("store");
    let (rootfs, config, first) = run(&store, &podman, &context, r#"{"GREETING":"hi"}"#);
    assert_eq!(
        std::fs::read_to_string(rootfs.join("etc/hello")).expect("hello"),
        "hello\n"
    );
    assert!(rootfs.join("usr/bin/tool").is_file());
    let config = String::from_utf8_lossy(&config).into_owned();
    assert!(config.contains("\"greeting\":\"hi\""), "{config}");
    // The step's own podman store is gone, its files with it.
    let left: Vec<_> = walkdir(&store)
        .into_iter()
        .filter(|path| path.to_string_lossy().contains("podman-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // The same inputs again: kept, so podman is not run. A program that
    // does not exist stands for it.
    let (_, _, second) = run(
        &store,
        "/nonexistent/podman",
        &context,
        r#"{"GREETING":"hi"}"#,
    );
    assert_eq!(first, second);
    assert_eq!(DOCKERFILE_NAME, "gaia.source.dockerfile");
}

#[test]
fn a_failed_build_says_why_and_leaves_no_store() {
    let Some(podman) = podman() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let context = dir.path().join("context");
    write(
        &context.join("Dockerfile"),
        "FROM scratch\nCOPY missing /missing\n",
    );
    let store = dir.path().join("store");
    let error = build(
        &store.display().to_string(),
        &podman,
        &context.join("Dockerfile").display().to_string(),
        &context.display().to_string(),
        "",
        &format!("sha256:{}", "cd".repeat(32)),
        &Ctx::new(),
    )
    .expect_err("fails");
    println!("{error}");
    let tail = error.stderr_tail().join("\n");
    assert!(tail.contains("missing"), "{error}: {tail}");
    let left: Vec<_> = walkdir(&store)
        .into_iter()
        .filter(|path| path.to_string_lossy().contains("podman-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

fn walkdir(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(read) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            out.extend(walkdir(&path));
        }
        out.push(path);
    }
    out
}
