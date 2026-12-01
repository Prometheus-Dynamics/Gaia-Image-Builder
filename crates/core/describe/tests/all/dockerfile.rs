//! An image source built from a Dockerfile: its build inputs' digest, the
//! FROM lines that must be pinned, where its files may be, and the same
//! through `extends`.

use gaia_describe::{Component, Error, Product, Source};
use gaia_lock::Want;
use std::path::Path;

const PINNED: &str =
    "debian:trixie@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2";

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// A repository (with `.git`) holding a component whose `root` is built
/// from `docker/build/Dockerfile`, with `image` as the source's table.
fn repo(image: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join("repo/.git")).expect("mkdir");
    write(
        root,
        "repo/components/c/component.toml",
        &format!("version = 1\nname = \"c\"\n[sources.root]\nimage = {image}\n"),
    );
    write(
        root,
        "repo/components/c/docker/build/Dockerfile",
        &format!("# the build root\nFROM {PINNED}\nCOPY setup.sh /setup.sh\nRUN /setup.sh\n"),
    );
    write(
        root,
        "repo/components/c/docker/build/setup.sh",
        "#!/bin/sh\ntrue\n",
    );
    write(root, "repo/components/c/docker/build/etc/conf", "a = 1\n");
    write(root, "repo/components/c/README", "not an input\n");
    dir
}

const IMAGE: &str = r#"{ dockerfile = "docker/build/Dockerfile", context = "docker/build" }"#;

fn component(dir: &Path) -> Result<Component, Error> {
    Component::read(dir.join("repo/components/c/component.toml"))
}

fn digest(dir: &Path) -> String {
    match &component(dir).expect("reads").sources["root"] {
        Source::Dockerfile { digest, .. } => digest.clone(),
        other => panic!("not a Dockerfile source: {other:?}"),
    }
}

fn read_error(dir: &Path) -> Error {
    let error = component(dir).expect_err("an error");
    println!("{error}");
    error
}

#[test]
fn the_digest_changes_with_each_input_and_no_other_file() {
    let dir = repo(IMAGE);
    let root = dir.path();
    let first = digest(root);
    assert!(first.starts_with("sha256:") && first.len() == 71, "{first}");
    assert_eq!(digest(root), first, "the same files, the same digest");

    // Files outside the context are not inputs.
    write(root, "repo/components/c/README", "changed\n");
    write(
        root,
        "repo/components/c/docker/other/file",
        "beside the context\n",
    );
    write(root, "repo/unrelated", "x\n");
    assert_eq!(digest(root), first);

    let build = root.join("repo/components/c/docker/build");
    let mut seen = vec![first];
    let mut changed = |what: &str, change: &dyn Fn()| {
        change();
        let now = digest(root);
        assert!(!seen.contains(&now), "{what} did not change the digest");
        seen.push(now);
    };
    changed("the Dockerfile", &|| {
        write(
            &build,
            "Dockerfile",
            &format!("FROM {PINNED}\nCOPY setup.sh /s\n"),
        );
    });
    changed("a context file", &|| {
        write(&build, "setup.sh", "#!/bin/sh\nexit 0\n")
    });
    changed("a file in a subdirectory", &|| {
        write(&build, "etc/conf", "a = 2\n")
    });
    changed("a new file", &|| write(&build, "etc/new", ""));
    changed("an executable bit", &|| {
        std::fs::set_permissions(
            build.join("setup.sh"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .expect("chmod");
    });
    changed("a link", &|| {
        std::os::unix::fs::symlink("conf", build.join("etc/link")).expect("link");
    });
    changed("a removed file", &|| {
        std::fs::remove_file(build.join("etc/new")).expect("rm");
    });
    changed("the build args", &|| {
        write(
            root,
            "repo/components/c/component.toml",
            &format!(
                "version = 1\nname = \"c\"\n[sources.root]\nimage = {}\n",
                IMAGE.replace(" }", ", args = { VERSION = \"2\" } }")
            ),
        );
    });

    // The whole repository moved: the same inputs, the same digest.
    let last = seen.last().expect("one").clone();
    let moved = tempfile::tempdir().expect("tempdir");
    std::fs::rename(root.join("repo"), moved.path().join("repo")).expect("move");
    assert_eq!(digest(moved.path()), last);
}

#[test]
fn the_lock_wants_its_dockerfile_and_digest() {
    let dir = repo(IMAGE);
    let component = component(dir.path()).expect("reads");
    let wants = component.wants();
    let (_, want) = wants
        .iter()
        .find(|(name, _)| name == "c.root")
        .expect("c.root");
    let Want::Dockerfile { path, digest } = want else {
        panic!("{want:?}");
    };
    assert!(
        path.ends_with("components/c/docker/build/Dockerfile"),
        "{path}"
    );
    assert_eq!(*digest, self::digest(dir.path()));
}

#[test]
fn the_context_defaults_to_the_dockerfiles_directory() {
    let dir = repo(r#"{ dockerfile = "docker/build/Dockerfile" }"#);
    let written = digest(dir.path());
    let dir2 = repo(IMAGE);
    assert_eq!(written, digest(dir2.path()));
}

#[test]
fn an_unpinned_image_names_the_dockerfiles_line() {
    let dir = repo(IMAGE);
    let dockerfile = "repo/components/c/docker/build/Dockerfile";
    for (text, line, says) in [
        (
            "# a comment\n\nFROM debian:trixie\n",
            3,
            "`FROM debian:trixie` is not pinned by digest",
        ),
        (
            "FROM --platform=linux/amd64 debian\n",
            1,
            "`FROM debian` is not pinned",
        ),
        ("ARG BASE\nFROM ${BASE}\n", 2, "takes a variable"),
        ("FROM debian@sha256:1234\n", 1, "not pinned by digest"),
        (
            &format!("FROM {PINNED} AS build\nRUN true \\\n && true\nCOPY --from=alpine:3 /x /x\n"),
            4,
            "`COPY --from alpine:3` is not pinned",
        ),
        (
            &format!("FROM {PINNED}\nRUN --mount=type=bind,from=busybox,target=/b true\n"),
            2,
            "`RUN --from busybox` is not pinned",
        ),
    ] {
        write(dir.path(), dockerfile, text);
        let error = read_error(dir.path());
        assert_eq!(error.key, "sources.root.image.dockerfile", "{error}");
        assert!(
            error
                .message
                .contains(&format!("docker/build/Dockerfile:{line}: ")),
            "{text}: {error}"
        );
        assert!(error.message.contains(says), "{text}: {error}");
    }
    // Pinned images, `scratch`, earlier stages by name or number pass.
    write(
        dir.path(),
        dockerfile,
        &format!(
            "FROM {PINNED} AS Build\nRUN true\nFROM scratch\nCOPY --from=build /a /a\nCOPY --from=0 /b /b\nRUN --mount=type=cache,target=/c true\n"
        ),
    );
    component(dir.path()).expect("pinned");
}

#[test]
fn a_missing_file_or_one_outside_the_repository_names_its_key() {
    let dir = repo(r#"{ dockerfile = "docker/none/Dockerfile", context = "docker/build" }"#);
    let error = read_error(dir.path());
    assert_eq!(error.key, "sources.root.image.dockerfile");
    assert!(
        error
            .message
            .contains("docker/none/Dockerfile is not a file"),
        "{error}"
    );

    let dir = repo(r#"{ dockerfile = "docker/build/Dockerfile", context = "docker/none" }"#);
    assert_eq!(error_key(dir.path()), "sources.root.image.context");

    // The context is the directory above the repository.
    let dir = repo(r#"{ dockerfile = "docker/build/Dockerfile", context = "../../.." }"#);
    let error = read_error(dir.path());
    assert_eq!(error.key, "sources.root.image.context");
    assert!(error.message.contains("is outside"), "{error}");
    assert!(error.message.contains("checkout"), "{error}");

    // So is a Dockerfile reached through a link out of it.
    let dir = repo(IMAGE);
    write(
        dir.path(),
        "outside/Dockerfile",
        &format!("FROM {PINNED}\n"),
    );
    let build = dir.path().join("repo/components/c/docker/build");
    std::fs::remove_file(build.join("Dockerfile")).expect("rm");
    std::os::unix::fs::symlink(
        dir.path().join("outside/Dockerfile"),
        build.join("Dockerfile"),
    )
    .expect("link");
    assert_eq!(error_key(dir.path()), "sources.root.image.dockerfile");
}

fn error_key(dir: &Path) -> String {
    read_error(dir).key
}

#[test]
fn a_dockerfile_image_is_for_the_build_machine_and_its_table_is_checked() {
    let dir = repo(&IMAGE.replace(" }", " }\nplatform = \"target\""));
    let error = read_error(dir.path());
    assert!(
        error.message.contains("machine running the build"),
        "{error}"
    );

    let dir = repo(&IMAGE.replace(" }", " }\nplatform = \"host\""));
    component(dir.path()).expect("host is the default, and may be written");

    let dir = repo(r#"{ dockerfil = "docker/build/Dockerfile" }"#);
    let error = read_error(dir.path());
    assert!(error.message.contains("dockerfile"), "{error}");
}

/// A board product whose own source is built from a Dockerfile beside it,
/// and an app product beside the board product's repository that extends
/// it: the paths stay the base's, and so does the digest.
#[test]
fn through_extends_the_paths_are_the_declaring_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join("app/atlas/.git")).expect("mkdir");
    write(
        root,
        "app/atlas/products/base/product.toml",
        "version = 1\nname = \"base\"\n[sources.buildroot]\nimage = { dockerfile = \"docker/Dockerfile\" }\n[[images]]\nname = \"i\"\nboard = \"board.toml\"\nrecipe = \"r\"\n",
    );
    write(
        root,
        "app/atlas/products/base/docker/Dockerfile",
        &format!("FROM {PINNED}\n"),
    );
    write(root, "app/atlas/products/base/docker/file", "x\n");
    write(
        root,
        "app/atlas/products/base/board.toml",
        "version = 1\nname = \"b\"\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    write(
        root,
        "app/product.toml",
        "version = 1\nextends = \"atlas/products/base/product.toml\"\nname = \"app\"\n[sources.tools]\nimage = { dockerfile = \"docker/Dockerfile\" }\n",
    );
    write(
        root,
        "app/docker/Dockerfile",
        &format!("FROM {PINNED}\nCOPY . /\n"),
    );
    let base = Product::read(root.join("app/atlas/products/base/product.toml")).expect("base");
    let app = Product::read(root.join("app/product.toml")).expect("app");
    let Source::Dockerfile {
        dockerfile, digest, ..
    } = &app.sources["buildroot"]
    else {
        panic!("{:?}", app.sources);
    };
    assert!(
        dockerfile
            .path()
            .ends_with("atlas/products/base/docker/Dockerfile"),
        "{dockerfile:?}"
    );
    assert_eq!(app.sources["buildroot"], base.sources["buildroot"]);
    let Source::Dockerfile {
        dockerfile: own,
        digest: own_digest,
        ..
    } = &app.sources["tools"]
    else {
        panic!("{:?}", app.sources);
    };
    assert_eq!(own.path(), root.join("app/docker/Dockerfile"));
    assert_ne!(own_digest, digest);

    // An unpinned FROM in the base fails the app, naming the base's file.
    write(
        root,
        "app/atlas/products/base/docker/Dockerfile",
        "FROM debian\n",
    );
    let error = Product::read(root.join("app/product.toml")).expect_err("unpinned");
    println!("{error}");
    assert_eq!(
        error.file,
        root.join("app/atlas/products/base/product.toml")
    );
    assert_eq!(error.key, "sources.buildroot.image.dockerfile");
    assert!(error.message.contains("docker/Dockerfile:1: "), "{error}");
}
