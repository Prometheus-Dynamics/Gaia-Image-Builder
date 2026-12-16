//! A real Buildroot build: a minimal aarch64 config (busybox, a CPIO root
//! filesystem, Buildroot's bootlin toolchain), built twice from the same
//! inputs and once more with one fragment changed.
//!
//! Gated: it runs only with `GAIA_BUILDROOT_TESTS=1`, and then needs
//! `GAIA_BUILDROOT_SOURCE` (a Buildroot tree) and `GAIA_BUILDROOT_DL` (a
//! download cache holding what the config fetches). Without the gate it
//! prints SKIPPED. Optional: `GAIA_BUILDROOT_CPUS` (a CPU list, `taskset`
//! at `/usr/bin/taskset`), `GAIA_BUILDROOT_JOBS` (default 4).

use gaia_os_buildroot::{BuildrootHost, ConfigFragment, OsConfig, build_os};
use gaia_step::{Ctx, Store, logs_dir, step_records};
use gaia_types::{Artifact, Tree};
use std::fs;
use std::path::{Path, PathBuf};

const BASE: &str = "\
BR2_aarch64=y
BR2_TOOLCHAIN_EXTERNAL=y
BR2_TOOLCHAIN_EXTERNAL_BOOTLIN=y
BR2_TOOLCHAIN_EXTERNAL_BOOTLIN_AARCH64_GLIBC_BLEEDING_EDGE=y
BR2_PACKAGE_BUSYBOX=y
BR2_TARGET_ROOTFS_CPIO=y
BR2_TARGET_ROOTFS_CPIO_GZIP=y
";

fn gated() -> bool {
    if std::env::var_os("GAIA_BUILDROOT_TESTS").is_none() {
        println!(
            "SKIPPED: set GAIA_BUILDROOT_TESTS=1 with GAIA_BUILDROOT_SOURCE and GAIA_BUILDROOT_DL"
        );
        return false;
    }
    true
}

fn env_path(name: &str) -> String {
    let value = std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    assert!(Path::new(&value).is_absolute(), "{name} must be absolute");
    value
}

/// Bytes under `path`, following nothing: links count as their own size.
fn size(path: &Path) -> u64 {
    let meta = fs::symlink_metadata(path).expect("metadata");
    if meta.is_dir() {
        fs::read_dir(path)
            .expect("read_dir")
            .map(|entry| size(&entry.expect("entry").path()))
            .sum()
    } else {
        meta.len()
    }
}

struct Run {
    made: bool,
    outputs: Vec<(String, u64)>,
    rootfs: PathBuf,
    images: PathBuf,
    config: PathBuf,
    logs: PathBuf,
    /// The root filesystem's entries: owners and modes from Buildroot.
    entries: Vec<gaia_types::FileEntry>,
}

fn build(
    store_dir: &Path,
    source: &Tree,
    fragments: Vec<ConfigFragment>,
    host: &BuildrootHost,
) -> Run {
    let store_path = store_dir.display().to_string();
    let (
        rootfs,
        kernel,
        device_trees,
        modules,
        bootloader,
        images,
        config,
        _kernel_build,
        _toolchain,
    ) = build_os(
        &store_path,
        source.clone(),
        &OsConfig {
            output: String::new(),
            fragments,
            ..OsConfig::default()
        },
        &[],
        &gaia_os_buildroot::no_seed(&store_path).expect("seed"),
        &host.clone(),
        &Ctx::new(),
    )
    .expect("the Buildroot step");
    let store = Store::open(store_dir).expect("store");
    let logs = logs_dir(&store);
    let made = step_records(&logs)
        .into_iter()
        .rev()
        .find(|record| record.step == "gaia.os.buildroot")
        .expect("a step record")
        .made;
    let mut outputs = Vec::new();
    let sized = |name: &str, object: &gaia_types::StoreRef| {
        let path = object.path_in(&store).expect("in the store");
        (name.to_string(), size(&path))
    };
    outputs.push(sized("rootfs", &rootfs.object));
    for (name, artifact) in [
        ("kernel", &kernel),
        ("device-trees", &device_trees),
        ("modules", &modules),
        ("bootloader", &bootloader),
        ("images", &images),
        ("config", &config),
    ] {
        let Artifact { object, .. } = artifact;
        outputs.push(sized(name, object));
    }
    let root = |object: &gaia_types::StoreRef| object.path_in(&store).expect("in the store");
    Run {
        made,
        outputs,
        rootfs: root(&rootfs.object),
        entries: rootfs.entries.clone(),
        images: root(&images.object),
        config: root(&config.object),
        logs,
    }
}

fn minimal_fragment(text_extra: &str) -> Vec<ConfigFragment> {
    vec![
        ConfigFragment {
            name: "minimal-aarch64".into(),
            text: BASE.into(),
        },
        ConfigFragment {
            name: "proof".into(),
            text: text_extra.into(),
        },
    ]
}

/// The packages make built in the newest run of this step, read from its
/// run log (`>>> <package> <version> Building` lines).
fn built_in_last_run(logs: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut stack = vec![logs.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("logs").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    let newest = files
        .iter()
        .rev()
        .find(|path| fs::read_to_string(path).is_ok_and(|text| text.contains(">>> ")))
        .expect("a run log");
    let text = fs::read_to_string(newest).expect("read log");
    text.lines()
        .filter_map(|line| {
            let rest = line.split_once(">>> ")?.1;
            let rest = rest.strip_suffix(" Building")?;
            rest.split_whitespace().next().map(str::to_string)
        })
        .collect()
}

#[test]
fn a_minimal_aarch64_buildroot_build_and_its_rebuilds() {
    if !gated() {
        return;
    }
    let source = PathBuf::from(env_path("GAIA_BUILDROOT_SOURCE"));
    let download = env_path("GAIA_BUILDROOT_DL");
    let jobs: u32 = std::env::var("GAIA_BUILDROOT_JOBS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let cpus = std::env::var("GAIA_BUILDROOT_CPUS").unwrap_or_default();
    let host = BuildrootHost {
        make: "/usr/bin/make".into(),
        taskset: "/usr/bin/taskset".into(),
        cpus,
        jobs,
        download_dir: download,
        download_pool: String::new(),
        ccache_dir: String::new(),
        mirror: String::new(),
        config_only: false,
        dev_reuse: String::new(),
        bwrap: ["/usr/bin/bwrap"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
            .unwrap_or_default()
            .into(),
        locked: false,
        patches: String::new(),
        machine: true,
        root: String::new(),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let store_dir = dir.path().join("store");
    let store = Store::open(&store_dir).expect("store");
    let source_tree = Tree {
        object: store
            .put_tree(&source)
            .expect("source into the store")
            .into(),
        entries: Vec::new(),
    };
    drop(store);

    let first = build(&store_dir, &source_tree, minimal_fragment(""), &host);
    println!("first build made={} outputs:", first.made);
    for (name, bytes) in &first.outputs {
        println!("  {name}: {bytes} bytes");
    }
    assert!(first.made, "a first build makes its outputs");
    // The owners and modes Buildroot gives an image, not the build user's.
    let mode = |path: &str| {
        first
            .entries
            .iter()
            .find(|e| e.path == path)
            .map(|e| (e.mode, e.uid, e.gid))
    };
    println!("rootfs entries: {}", first.entries.len());
    for path in ["bin/busybox", "etc/shadow", "root", "tmp"] {
        println!(
            "  {path}: {:?}",
            mode(path).map(|(m, u, g)| (format!("{m:o}"), u, g))
        );
    }
    assert_eq!(
        mode("bin/busybox"),
        Some((0o4755, 0, 0)),
        "busybox is setuid"
    );
    assert_eq!(
        mode("etc/shadow"),
        Some((0o600, 0, 0)),
        "shadow is root's alone"
    );
    assert_eq!(mode("root"), Some((0o700, 0, 0)), "/root is root's alone");
    assert!(
        !first.images.join("rootfs.tar").exists(),
        "the tar the entries are read from is not an output"
    );
    assert!(
        first.rootfs.join("bin/busybox").is_file(),
        "busybox is in the root filesystem"
    );
    assert!(
        first.images.join("rootfs.cpio.gz").is_file(),
        "the CPIO root filesystem is in images"
    );
    let config = fs::read_to_string(&first.config).expect("config");
    assert!(
        config.contains("BR2_aarch64=y"),
        "the resolved config names the arch"
    );

    let again = build(&store_dir, &source_tree, minimal_fragment(""), &host);
    println!("same inputs again: made={}", again.made);
    assert!(
        !again.made,
        "the same inputs are found in the store and nothing is made"
    );

    let changed = build(
        &store_dir,
        &source_tree,
        minimal_fragment("BR2_TARGET_GENERIC_HOSTNAME=\"gaia-proof\"\n"),
        &host,
    );
    let rebuilt = built_in_last_run(&changed.logs);
    println!("one fragment changed: made={}", changed.made);
    println!("packages make built in that run: {rebuilt:?}");
    assert!(
        changed.made,
        "a changed fragment is a new key and makes again"
    );
    assert!(
        fs::read_to_string(&changed.config)
            .expect("config")
            .contains("BR2_TARGET_GENERIC_HOSTNAME=\"gaia-proof\""),
        "the changed fragment is in the resolved config"
    );
}

/// What Buildroot's fakeroot stage does reaches the root filesystem: the
/// users a users table names (mkusers), and a post-fakeroot script's work,
/// run after Buildroot's own tables. The script removes a file, changes
/// one, adds one and makes a device node under /dev. The root filesystem
/// is the tar Buildroot packed then: the removed file is gone, the changed
/// and added ones are as the script left them, the user is in passwd, group
/// and shadow, and the /dev node is listed in the step's `rootfs` detail
/// (left out of the tree: devtmpfs covers /dev). A second build whose
/// script also makes a node in /etc fails, naming it; a third whose script
/// sets a file capability has it in the file's entry, and an ext4 image of
/// that root has it on the file. The toolchain is
/// bootlin's aarch64 glibc stable, as a Buildroot product's download cache
/// commonly holds it.
#[test]
fn the_fakeroot_stages_work_reaches_the_root_filesystem() {
    if !gated() {
        return;
    }
    let source = PathBuf::from(env_path("GAIA_BUILDROOT_SOURCE"));
    let download = env_path("GAIA_BUILDROOT_DL");
    let jobs: u32 = std::env::var("GAIA_BUILDROOT_JOBS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let host = BuildrootHost {
        make: "/usr/bin/make".into(),
        taskset: "/usr/bin/taskset".into(),
        cpus: std::env::var("GAIA_BUILDROOT_CPUS").unwrap_or_default(),
        jobs,
        download_dir: download,
        download_pool: String::new(),
        ccache_dir: String::new(),
        mirror: String::new(),
        config_only: false,
        dev_reuse: String::new(),
        bwrap: ["/usr/bin/bwrap"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .unwrap_or_default()
            .into(),
        locked: false,
        patches: String::new(),
        machine: true,
        root: String::new(),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let users = dir.path().join("users.table");
    fs::write(
        &users,
        "gaiauser -1 gaiagroup -1 * /home/gaiauser /bin/sh - Gaia test user\n",
    )
    .expect("users table");
    let script = |name: &str, extra: &str| {
        let path = dir.path().join(name);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nset -e\n\
                 rm \"$1/etc/issue\"\n\
                 echo fakeroot-was-here > \"$1/etc/hostname\"\n\
                 echo added > \"$1/etc/gaia-added\"\n\
                 mknod \"$1/dev/gaia-node\" c 1 3\n{extra}"
            ),
        )
        .expect("script");
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod");
        path
    };
    let fragments = |script: &Path| {
        vec![ConfigFragment {
            name: "fakeroot-stage".into(),
            text: format!(
                "BR2_aarch64=y\n\
                 BR2_TOOLCHAIN_EXTERNAL=y\n\
                 BR2_TOOLCHAIN_EXTERNAL_BOOTLIN=y\n\
                 BR2_TOOLCHAIN_EXTERNAL_BOOTLIN_AARCH64_GLIBC_STABLE=y\n\
                 BR2_PACKAGE_BUSYBOX=y\n\
                 BR2_ROOTFS_USERS_TABLES=\"{}\"\n\
                 BR2_ROOTFS_POST_FAKEROOT_SCRIPT=\"{}\"\n",
                users.display(),
                script.display()
            ),
        }]
    };
    let store_dir = dir.path().join("store");
    let store = Store::open(&store_dir).expect("store");
    let source_tree = Tree {
        object: store
            .put_tree(&source)
            .expect("source into the store")
            .into(),
        entries: Vec::new(),
    };
    drop(store);

    let run = build(
        &store_dir,
        &source_tree,
        fragments(&script("dev.sh", "")),
        &host,
    );
    assert!(run.made, "a first build makes its outputs");
    assert!(
        !run.rootfs.join("etc/issue").exists(),
        "a file the post-fakeroot script removed is in the root filesystem"
    );
    assert_eq!(
        fs::read_to_string(run.rootfs.join("etc/hostname")).expect("hostname"),
        "fakeroot-was-here\n",
        "a file the post-fakeroot script changed is not as it left it"
    );
    assert_eq!(
        fs::read_to_string(run.rootfs.join("etc/gaia-added")).expect("added"),
        "added\n"
    );
    for file in ["etc/passwd", "etc/group", "etc/shadow"] {
        let text = fs::read_to_string(run.rootfs.join(file)).expect(file);
        let wanted = if file == "etc/group" {
            "gaiagroup:"
        } else {
            "gaiauser:"
        };
        assert!(
            text.lines().any(|line| line.starts_with(wanted)),
            "mkusers' user is not in {file}:\n{text}"
        );
    }
    assert!(
        !run.rootfs.join("dev/gaia-node").exists(),
        "a device node in the tree"
    );
    let record = step_records(&run.logs)
        .into_iter()
        .rev()
        .find(|record| record.step == "gaia.os.buildroot")
        .expect("a step record");
    let detail = &record.report.details["rootfs"];
    println!("rootfs detail: {detail}");
    assert!(
        detail["devices"]
            .as_array()
            .expect("devices")
            .iter()
            .any(|device| device == "dev/gaia-node char 1:3"),
        "the /dev node is not listed: {detail}"
    );

    let store_path = store_dir.display().to_string();
    let error = build_os(
        &store_path,
        source_tree.clone(),
        &OsConfig {
            output: String::new(),
            fragments: fragments(&script("etc.sh", "mknod \"$1/etc/gaia-node\" c 1 3\n")),
            ..OsConfig::default()
        },
        &[],
        &gaia_os_buildroot::no_seed(&store_path).expect("seed"),
        &host,
        &Ctx::new(),
    )
    .expect_err("a device node outside /dev");
    let error = error.to_string();
    println!("second build: {error}");
    assert!(
        error.contains("outside /dev") && error.contains("etc/gaia-node char 1:3"),
        "{error}"
    );

    // A file capability set under fakeroot (as a permission table's
    // `|xattr` line sets one) is in the tar, and so in the file's entry,
    // with its bytes.
    let capability = [vec![1u8, 0, 0, 2], vec![0u8; 16]].concat();
    let run = build(
        &store_dir,
        &source_tree,
        fragments(&script(
            "cap.sh",
            "python3 -c 'import os, sys; os.setxattr(sys.argv[1] + \"/etc/gaia-added\", \
             \"security.capability\", bytes.fromhex(\"01000002\" + \"00\" * 16))' \"$1\"\n",
        )),
        &host,
    );
    let entry = run
        .entries
        .iter()
        .find(|entry| entry.path == "etc/gaia-added")
        .expect("the file with the capability has an entry");
    println!("third build: {entry:?}");
    assert_eq!(
        entry.xattrs,
        std::collections::BTreeMap::from([("security.capability".to_string(), capability.clone())])
    );
    // And from there in an image: an ext4 of the root, read with debugfs.
    let tool = |name: &str| {
        ["/usr/sbin", "/sbin", "/usr/bin"]
            .iter()
            .map(|dir| format!("{dir}/{name}"))
            .find(|path| Path::new(path).exists())
    };
    let (Some(mke2fs), Some(debugfs)) = (tool("mke2fs"), tool("debugfs")) else {
        println!("SKIPPED: e2fsprogs is not installed; the image is not read back");
        return;
    };
    let store = Store::open(&store_dir).expect("store");
    let image = gaia_fs_ext4::fs_ext4(
        &store_path,
        &mke2fs,
        &debugfs,
        Tree {
            object: store
                .put_tree(&run.rootfs)
                .expect("the root, as stored")
                .into(),
            entries: run.entries.clone(),
        },
        0,
        16 * 1024 * 1024,
        "rootfs",
        false,
        0,
        "",
        0,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect("an ext4 of the root");
    let read = dir.path().join("capability.bin");
    let out = std::process::Command::new(&debugfs)
        .arg("-R")
        .arg(format!(
            "ea_get -f {} /etc/gaia-added security.capability",
            read.display()
        ))
        .arg(image.object.path_in(&store).expect("in store"))
        .output()
        .expect("debugfs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(&read).expect("the value in the image"), capability);
    println!("third build: security.capability read back from the ext4 image");
}

/// A second store builds without fetching: the first store's build puts
/// its download directory's files into the pool by their hashes, and the
/// second's download directory, empty, is filled from the pool before make
/// runs. Both may fetch only from a mirror that does not exist, so a file
/// the pool did not give fails the second build.
#[test]
fn a_new_store_takes_its_downloads_from_the_pool() {
    if !gated() {
        return;
    }
    let source = PathBuf::from(env_path("GAIA_BUILDROOT_SOURCE"));
    let filled = env_path("GAIA_BUILDROOT_DL");
    let jobs: u32 = std::env::var("GAIA_BUILDROOT_JOBS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let dir = tempfile::tempdir().expect("tempdir");
    let pool = dir.path().join("pool");
    let empty = dir.path().join("dl-two");
    fs::create_dir(&empty).expect("dl");
    let host = |download_dir: String| BuildrootHost {
        make: "/usr/bin/make".into(),
        taskset: "/usr/bin/taskset".into(),
        cpus: std::env::var("GAIA_BUILDROOT_CPUS").unwrap_or_default(),
        jobs,
        download_dir,
        download_pool: pool.display().to_string(),
        ccache_dir: String::new(),
        mirror: String::new(),
        config_only: false,
        dev_reuse: String::new(),
        bwrap: ["/usr/bin/bwrap"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .unwrap_or_default()
            .into(),
        locked: false,
        patches: String::new(),
        machine: true,
        root: String::new(),
    };
    // The toolchain a product's download directory commonly holds, as in
    // the fakeroot test.
    let fragments = || {
        vec![ConfigFragment {
            name: "pool".into(),
            text: "BR2_aarch64=y\n\
                   BR2_TOOLCHAIN_EXTERNAL=y\n\
                   BR2_TOOLCHAIN_EXTERNAL_BOOTLIN=y\n\
                   BR2_TOOLCHAIN_EXTERNAL_BOOTLIN_AARCH64_GLIBC_STABLE=y\n\
                   BR2_PACKAGE_BUSYBOX=y\n\
                   BR2_PRIMARY_SITE=\"file:///nonexistent-gaia-mirror\"\n\
                   BR2_PRIMARY_SITE_ONLY=y\n"
                .into(),
        }]
    };
    let details = |store_dir: &Path| {
        let store = Store::open(store_dir).expect("store");
        let record = step_records(&logs_dir(&store))
            .into_iter()
            .rev()
            .find(|record| record.step == "gaia.os.buildroot")
            .expect("a step record");
        record.report.details.clone()
    };
    let mut runs = Vec::new();
    for (name, download_dir) in [
        ("one", filled.clone()),
        ("two", empty.display().to_string()),
    ] {
        let store_dir = dir.path().join(name);
        let store = Store::open(&store_dir).expect("store");
        let source_tree = Tree {
            object: store.put_tree(&source).expect("source").into(),
            entries: Vec::new(),
        };
        drop(store);
        let run = build(&store_dir, &source_tree, fragments(), &host(download_dir));
        assert!(run.made);
        let details = details(&store_dir);
        println!(
            "{name}: {} / {}",
            details["download-pool"], details["download-pool-after"]
        );
        runs.push(details);
    }
    assert!(
        runs[0]["download-pool"]["kept"].as_u64() > Some(0),
        "the first store's files went into the pool"
    );
    assert!(
        runs[1]["download-pool"]["seeded"].as_u64() > Some(0),
        "the second store's came from it"
    );
    assert_eq!(
        runs[1]["download-pool-after"]["kept"], 0,
        "nothing new was fetched"
    );
    // Each file in the second download directory is a pool file.
    let pooled: std::collections::BTreeSet<u64> = fs::read_dir(&pool)
        .expect("pool")
        .flatten()
        .map(|e| std::os::unix::fs::MetadataExt::ino(&e.metadata().expect("meta")))
        .collect();
    let mut stack = vec![empty.clone()];
    let mut files = 0;
    while let Some(at) = stack.pop() {
        for entry in fs::read_dir(&at).expect("dl").flatten() {
            let meta = entry.metadata().expect("meta");
            let name = entry.file_name().to_string_lossy().into_owned();
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() && !name.starts_with('.') {
                files += 1;
                assert!(
                    pooled.contains(&std::os::unix::fs::MetadataExt::ino(&meta)),
                    "{} did not come from the pool",
                    entry.path().display()
                );
            }
        }
    }
    assert!(files > 0);
}
