//! A small workspace, built twice in two fresh stores: the same bytes.
//!
//! The workspace has a binary, a library it uses by path, and a crates.io
//! dependency taken from a vendored tree, so the build is offline. The image
//! is `debian:trixie-slim`, pinned by its index digest and pulled by the OCI
//! source node (this needs the network). The toolchain is a pinned Rust
//! release: its official files, fetched once into the test target's scratch
//! directory, checked by digest and laid into a sysroot with `lay_out`, as
//! the toolchain step does; the host's own Rust is not used. Where
//! bubblewrap or user namespaces are missing the tests say SKIPPED, unless
//! `GAIA_REQUIRE_SANDBOX=1`, when they fail. Where the pull or the release's
//! files are missing they say SKIPPED, unless `GAIA_REQUIRE_TOOLS=1`, when
//! they fail.

use gaia_build_rust::build_rust;
use gaia_source_oci::source;
use gaia_step::Ctx;
use gaia_store::{Store, file_digest};
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const BWRAP: &str = "/usr/bin/bwrap";
const CURL: &str = "/usr/bin/curl";
/// The image: the index of `debian:trixie-slim`, pinned, for linux/amd64.
const IMAGE: &str = "docker.io/library/debian:trixie-slim";
const IMAGE_DIGEST: &str =
    "sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2";
const TRIPLE: &str = "aarch64-unknown-linux-musl";

/// The checksum the lock and the vendored crate agree on.
const TINY_SUM: &str = "5f2c9a1e0b7d4c3e8a6f1b2d9c0e7a4b3c6d8e1f2a5b7c9d0e3f6a8b1c4d7e0f";

fn required(var: &str) -> bool {
    std::env::var_os(var).is_some()
}

/// Whether bubblewrap runs here. Missing, it is a skip unless required.
fn sandbox_here() -> bool {
    let ok = Path::new(BWRAP).exists()
        && std::process::Command::new(BWRAP)
            .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
            .status()
            .is_ok_and(|s| s.success());
    if !ok {
        assert!(
            !required("GAIA_REQUIRE_SANDBOX"),
            "GAIA_REQUIRE_SANDBOX is set, and no sandbox runs here"
        );
        println!("SKIPPED: no bubblewrap with user namespaces here");
    }
    ok
}

/// A heavy case's verdict: kept under its test binary (which holds the
/// pinned release's and the image's digests) and the sandbox's bwrap, so an
/// unchanged case is not built again locally (CI runs it every time; see
/// gaia-verdict).
fn verdict(case: &str) -> gaia_verdict::Verdict {
    gaia_verdict::Verdict::new(
        &format!("build_rust::{case}"),
        env!("CARGO_MANIFEST_DIR"),
        &[(
            "bwrap",
            gaia_verdict::identity(Path::new(BWRAP), &["--version"]),
        )],
        &[],
    )
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn workspace(dir: &Path) {
    write(
        &dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"shout\"]\nresolver = \"2\"\n\n[profile.release]\nopt-level = \"s\"\npanic = \"abort\"\n",
    );
    write(
        &dir.join("shout/Cargo.toml"),
        "[package]\nname = \"shout\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        &dir.join("shout/src/lib.rs"),
        "pub fn shout(s: &str) -> String { s.to_uppercase() + \"!\" }\n",
    );
    write(
        &dir.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nshout = { path = \"../shout\" }\ntiny = \"1\"\n\n[features]\nloud = []\n",
    );
    write(
        &dir.join("app/src/main.rs"),
        "fn main() {\n    let word = if cfg!(feature = \"loud\") { \"loud\" } else { \"quiet\" };\n    println!(\"{} {}\", shout::shout(word), tiny::answer());\n}\n",
    );
    write(
        &dir.join("Cargo.lock"),
        &format!(
            "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"shout\",\n \"tiny\",\n]\n\n[[package]]\nname = \"shout\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"tiny\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{TINY_SUM}\"\n"
        ),
    );
}

/// What `cargo vendor` would write for `tiny`.
fn vendored(dir: &Path) {
    write(
        &dir.join("tiny/Cargo.toml"),
        "[package]\nname = \"tiny\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    write(
        &dir.join("tiny/src/lib.rs"),
        "pub fn answer() -> u32 { 42 }\n",
    );
    write(
        &dir.join("tiny/.cargo-checksum.json"),
        &format!("{{\"files\":{{}},\"package\":\"{TINY_SUM}\"}}"),
    );
}

/// The release the tests build with, and its files for an x86_64 host and
/// the target, with the digests static.rust-lang.org publishes for them.
const RELEASE: &str = "1.99.0";
const PIECES: &[(&str, &str)] = &[
    (
        "rustc-1.99.0-x86_64-unknown-linux-gnu",
        "77171ba2a0345fdf2abc4fedda55d6de078dae7a68527c28be8c77dcc9604bd5",
    ),
    (
        "cargo-1.99.0-x86_64-unknown-linux-gnu",
        "d7674918d28093097614cd9728b6ca60db9ea3038f640f0bd1e9a4188c7568ce",
    ),
    (
        "rust-std-1.99.0-x86_64-unknown-linux-gnu",
        "3e58dff2d0b72196b5ea4e90536e174d400de88564a52694686b81e091169933",
    ),
    (
        "rust-std-1.99.0-aarch64-unknown-linux-musl",
        "ea8fd309578a09c9e12401621a470e6d6b1047f25933207fb8a39d66647d4561",
    ),
];

/// The release's sysroot, made once per target directory (the tests run as
/// separate processes, so one holds a lock while it makes it). Not on an
/// x86_64 host, or missing the network, a skip unless required.
///
/// A sysroot found made is used only when it still matches the listing
/// written with it (every path, mode and content: [`listing`]); else it is
/// made again, and the reason printed. The made mark tells a finished
/// sysroot from a partial one; the listing tells one that is the same from
/// one a cache gave back changed (CI keeps it in actions/cache, which
/// restores as an ordinary user and drops the bits such a user cannot set).
fn sysroot() -> Option<PathBuf> {
    let skip = |why: String| {
        assert!(
            !required("GAIA_REQUIRE_TOOLS"),
            "GAIA_REQUIRE_TOOLS is set, and the Rust {RELEASE} release is missing: {why}"
        );
        println!("SKIPPED: the Rust {RELEASE} release is missing: {why}");
        None
    };
    if std::env::consts::ARCH != "x86_64" {
        return skip("its files here are for an x86_64 host".into());
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("rust-{RELEASE}"));
    let sysroot = dir.join("sysroot");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let held = std::fs::File::create(dir.join("lock")).expect("lock file");
    held.lock().expect("lock");
    let made = dir.join("sysroot.made");
    let listed = dir.join("sysroot.list");
    if made.is_file() && sysroot.is_dir() {
        match std::fs::read_to_string(&listed) {
            Ok(was) => {
                let now = listing(&sysroot);
                if now == was {
                    return Some(sysroot);
                }
                let changed = was
                    .lines()
                    .zip(now.lines())
                    .find(|(was, now)| was != now)
                    .map_or_else(
                        || "entries added or missing".to_string(),
                        |(was, now)| format!("{was:?} is now {now:?}"),
                    );
                println!("the sysroot is not as it was made ({changed}): making it again");
            }
            Err(error) => {
                println!("the sysroot has no listing ({error}): making it again");
            }
        }
    }
    // Unmarked before it is removed, so a run stopped while it is made
    // again finds no mark.
    let _ = std::fs::remove_file(&made);
    remove_stale(&sysroot);
    let making = dir.join("sysroot.new");
    remove_stale(&making);
    std::fs::create_dir(&making).expect("mkdir");
    for (name, sha) in PIECES {
        let file = dir.join(format!("{name}.tar.xz"));
        if !file.is_file() {
            let part = dir.join(format!("{name}.tar.xz.part"));
            let got = std::process::Command::new(CURL)
                .args(["-fsSL", "-o"])
                .arg(&part)
                .arg(format!("https://static.rust-lang.org/dist/{name}.tar.xz"))
                .status();
            if !matches!(got, Ok(status) if status.success()) {
                return skip(format!("{name} did not download"));
            }
            std::fs::rename(&part, &file).expect("rename");
        }
        let digest = file_digest(&file).expect("digest").to_string();
        assert_eq!(digest, format!("sha256:{sha}"), "{name}");
        let unpacked = dir.join(name);
        let _ = std::fs::remove_dir_all(&unpacked);
        std::fs::create_dir(&unpacked).expect("mkdir");
        let status = std::process::Command::new("tar")
            .args(["-xJf"])
            .arg(&file)
            .arg("-C")
            .arg(&unpacked)
            .arg("--strip-components=1")
            .status()
            .expect("tar");
        assert!(status.success(), "{name} did not unpack");
        gaia_build_rust::lay_out(&unpacked, &making).expect("laid out");
        std::fs::remove_dir_all(&unpacked).expect("rm");
    }
    std::fs::rename(&making, &sysroot).expect("rename");
    std::fs::write(&listed, listing(&sysroot)).expect("the listing");
    std::fs::write(&made, "made\n").expect("the made mark");
    Some(sysroot)
}

/// Every entry under `root`, one line each in path order: its mode (type
/// and permission bits), then a file's size and content digest, a link's
/// target, or `-` for a directory (whose size is the filesystem's, not the
/// tree's), then its path.
fn listing(root: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    let mut lines = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let meta = std::fs::symlink_metadata(&path).expect("metadata");
        let what = if meta.is_dir() {
            stack.extend(
                std::fs::read_dir(&path)
                    .expect("read_dir")
                    .map(|entry| entry.expect("entry").path()),
            );
            "-".to_string()
        } else if meta.is_symlink() {
            format!("-> {}", std::fs::read_link(&path).expect("link").display())
        } else {
            format!("{} {}", meta.len(), file_digest(&path).expect("digest"))
        };
        let name = path
            .strip_prefix(root)
            .expect("under the root")
            .to_path_buf();
        lines.push((name, format!("{:o} {what}", meta.mode())));
    }
    lines.sort();
    lines
        .iter()
        .map(|(name, line)| format!("{line} {}\n", name.display()))
        .collect()
}

/// Removes a tree a run left unfinished, or that a cache kept only part of:
/// CI's Rust cache keeps the directories under `target/` that are no build
/// profile, but removes every file in them, and a store's objects are read
/// only. Both caches here are trusted only with the mark written after
/// they were made, which such a cache removes too.
fn remove_stale(path: &Path) {
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if meta.is_dir() {
            let mode = meta.permissions().mode() | 0o700;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode));
            if let Ok(entries) = std::fs::read_dir(&dir) {
                stack.extend(entries.flatten().map(|entry| entry.path()));
            }
        }
    }
    match std::fs::remove_dir_all(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("{}: {error}", path.display()),
    }
}

/// A tree that is no toolchain, for the steps that refuse before one runs.
fn no_toolchain(store: &Path) -> Tree {
    let dir = tempfile::tempdir().expect("tempdir");
    stored_tree(store, dir.path())
}

/// The image, in `store` by digest. It is pulled once per target directory,
/// into a seed store there (the tests run as separate processes, so one
/// holds a lock while it pulls; later ones find the OCI step's entry there,
/// with no network), and put into `store` by its content: the same object.
/// Missing the network, a skip unless required.
fn pull(store: &Path) -> Option<Tree> {
    let seed_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("oci-seed");
    std::fs::create_dir_all(&seed_dir).expect("mkdir");
    let held = std::fs::File::create(seed_dir.join("lock")).expect("lock file");
    held.lock().expect("lock");
    let seed = seed_dir.join("store");
    let made = seed_dir.join("store.made");
    if !made.is_file() {
        remove_stale(&seed);
    }
    match source(
        &seed.display().to_string(),
        CURL,
        IMAGE,
        IMAGE_DIGEST,
        "linux/amd64",
        "",
        &Ctx::new(),
    ) {
        Ok((tree, _)) => {
            let image = image_in(store, &seed, &tree);
            std::fs::write(&made, "made\n").expect("the made mark");
            drop(held);
            Some(image)
        }
        Err(error) => {
            assert!(
                !required("GAIA_REQUIRE_TOOLS"),
                "GAIA_REQUIRE_TOOLS is set, and the image did not pull: {error}"
            );
            println!("SKIPPED: the image did not pull: {error}");
            None
        }
    }
}

fn stored_tree(store: &Path, dir: &Path) -> Tree {
    let store = Store::open(store).expect("store");
    Tree {
        object: store.put_tree(dir).expect("put").into(),
        entries: Vec::new(),
    }
}

/// The artifacts, and each file of the output tree: path, size and digest.
type Built = (Vec<Artifact>, Vec<(String, u64, String)>);

/// The image `pulled` into the store at `from`, put into the store at
/// `store` by its content: the same object, with no second pull.
fn image_in(store: &Path, from: &Path, pulled: &Tree) -> Tree {
    let from = Store::open(from).expect("store");
    let dir = pulled.object.path_in(&from).expect("the pulled image");
    let object = Store::open(store)
        .expect("store")
        .put_tree(&dir)
        .expect("put")
        .into();
    assert_eq!(
        object, pulled.object,
        "the image is one object in every store"
    );
    Tree {
        object,
        entries: pulled.entries.clone(),
    }
}

/// Builds `app` with `image` in the store under `root`; gives its artifacts
/// and their files.
fn build(
    root: &Path,
    sysroot: &Path,
    image: Tree,
    triple: &str,
    cpu: &str,
    features: &[&str],
) -> Built {
    let src = root.join("src");
    let vendor = root.join("vendor");
    workspace(&src);
    vendored(&vendor);
    let store = root.join("store");
    let toolchain = stored_tree(&store, sysroot);
    let (tree, artifacts) = build_rust(
        &store.display().to_string(),
        BWRAP,
        image,
        toolchain,
        stored_tree(&store, &src),
        stored_tree(&store, &vendor),
        "app",
        Some(&features.join(",")),
        None,
        triple,
        Some(&cpu.to_string()),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect("builds");
    let store = Store::open(&store).expect("store");
    let out = tree.object.path_in(&store).expect("in store");
    let mut files = Vec::new();
    for sub in ["bin", "lib"] {
        for entry in std::fs::read_dir(out.join(sub))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            files.push((
                format!("{sub}/{}", entry.file_name().to_string_lossy()),
                std::fs::metadata(&path).expect("size").len(),
                file_digest(&path).expect("digest").to_string(),
            ));
        }
    }
    files.sort();
    (artifacts, files)
}

/// Each toolchain is asked its own version: with two in one store, the second
/// is not told the first one's. (The toolchains are scripts that know their
/// version and build nothing, so each build fails after it asked.)
#[test]
fn every_toolchain_is_asked_its_version() {
    if !sandbox_here() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("store");
    let Some(image) = pull(&store) else {
        return;
    };
    workspace(&dir.path().join("src"));
    vendored(&dir.path().join("vendor"));
    let src = stored_tree(&store, &dir.path().join("src"));
    let vendor = stored_tree(&store, &dir.path().join("vendor"));
    for version in ["1.98.0", "1.99.0"] {
        let sysroot = dir.path().join(version);
        for program in ["rustc", "cargo"] {
            let path = sysroot.join("bin").join(program);
            write(
                &path,
                &format!(
                    "#!/bin/sh\ncase $1 in -*V) echo {program} {version} ;; *) exit 1 ;; esac\n"
                ),
            );
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let toolchain = stored_tree(&store, &sysroot);
        build_rust(
            &store.display().to_string(),
            BWRAP,
            image.clone(),
            toolchain,
            src.clone(),
            vendor.clone(),
            "app",
            None,
            None,
            TRIPLE,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .expect_err("a script builds nothing");
    }
    let mut asked = String::new();
    for log in std::fs::read_dir(dir.path().join("logs/gaia.build.rust.version")).expect("logs") {
        asked += &std::fs::read_to_string(log.expect("log").path()).expect("read");
    }
    for said in [
        "rustc 1.98.0",
        "cargo 1.98.0",
        "rustc 1.99.0",
        "cargo 1.99.0",
    ] {
        assert!(asked.contains(said), "{said} was not asked: {asked}");
    }
}

#[test]
fn aarch64_musl_twice_gives_identical_digests() {
    if !sandbox_here() {
        return;
    }
    let verdict = verdict("aarch64-musl-twice");
    if verdict.reused() {
        return;
    }
    let Some(sysroot) = sysroot() else {
        return;
    };
    let (a, b, c) = (
        tempfile::tempdir().expect("tempdir"),
        tempfile::tempdir().expect("tempdir"),
        tempfile::tempdir().expect("tempdir"),
    );
    // The image is pulled once, then put into the other two stores by its
    // content: one network fetch, and either every build has it or the test
    // is skipped (a pull that fails for one build of three is no result).
    let Some(image) = pull(&a.path().join("store")) else {
        return;
    };
    let image_b = image_in(&b.path().join("store"), &a.path().join("store"), &image);
    let image_c = image_in(&c.path().join("store"), &a.path().join("store"), &image);
    // The two builds compared, and the one with a feature, each in its own
    // store: independent, so they run at once.
    let (first, second, loud) = std::thread::scope(|s| {
        let first = s.spawn(|| build(a.path(), &sysroot, image, TRIPLE, "cortex-a55", &[]));
        let second = s.spawn(|| build(b.path(), &sysroot, image_b, TRIPLE, "cortex-a55", &[]));
        let loud = s.spawn(|| build(c.path(), &sysroot, image_c, TRIPLE, "cortex-a55", &["loud"]));
        (
            first.join().expect("first build"),
            second.join().expect("second build"),
            loud.join().expect("loud build"),
        )
    });
    let (artifacts, first) = first;
    let (_, second) = second;
    println!("{TRIPLE} cortex-a55 (sandboxed, image {IMAGE_DIGEST}):");
    for (path, size, digest) in &first {
        println!("  {path:<12} {size:>8} bytes  {digest}");
    }
    assert_eq!(first, second, "two stores, the same bytes");
    // No path of the build host is in the binary.
    let store = Store::open(a.path().join("store")).expect("store");
    let bytes = std::fs::read(artifacts[0].object.path_in(&store).expect("in")).expect("read");
    let root = a.path().display().to_string();
    assert!(
        !bytes.windows(root.len()).any(|w| w == root.as_bytes()),
        "{root} is in the binary"
    );
    let home = std::env::var("HOME").unwrap_or_default();
    assert!(
        home.is_empty() || !bytes.windows(home.len()).any(|w| w == home.as_bytes()),
        "{home} is in the binary"
    );
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0, "bin/app");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].kind, ArtifactKind::Binary);

    // A feature is another build.
    let (_, loud) = loud;
    assert_ne!(loud[0].2, first[0].2);

    // The run logs: every tool ran under bubblewrap, and cargo did.
    let mut tools = Vec::new();
    for dir in std::fs::read_dir(a.path().join("logs")).expect("logs") {
        let dir = dir.expect("entry").path();
        // Only this builder's steps: the image pull is the OCI source node's.
        if !dir.is_dir()
            || !dir
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("gaia.build.rust"))
        {
            continue;
        }
        for log in std::fs::read_dir(dir).expect("step logs") {
            let text = std::fs::read_to_string(log.expect("log").path()).expect("read");
            tools.extend(
                text.lines()
                    .filter_map(|l| l.strip_prefix("# tool ").map(String::from)),
            );
        }
    }
    println!("run log tools:");
    for tool in &tools {
        println!("  {tool}");
    }
    assert!(
        tools.iter().all(|t| t.starts_with(BWRAP)),
        "a tool ran outside the sandbox: {tools:?}"
    );
    assert!(
        tools
            .iter()
            .any(|t| t.contains("/toolchain/bin/cargo build")),
        "no cargo build in the run logs: {tools:?}"
    );
    verdict.passed();
}

/// A source like a real repository's: a crates.io dependency named only in
/// `Cargo.lock`, its own profile, and its own flags for the target in
/// `.cargo/config.toml`. Without the config's flag the program does not
/// compile, so a build that replaces the source's flags fails here.
fn repository(dir: &Path) {
    write(
        &dir.join("Cargo.toml"),
        "[package]\nname = \"svc\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ncfg-if = \"=1.0.0\"\n\n[profile.service]\ninherits = \"release\"\nopt-level = \"s\"\n",
    );
    write(
        &dir.join("src/main.rs"),
        "#[cfg(not(from_the_sources_config))]\ncompile_error!(\"the source's own rustflags were dropped\");\n\nconst CC: &str = env!(\"CC_aarch64_unknown_linux_musl\");\nconst CACHE: &str = env!(\"TOOL_CACHE_DIR\");\n\n#[cfg(not(from_the_tools_tree))]\ncompile_error!(\"the program in the tools tree did not run\");\n\nfn main() {\n    println!(\"{CC} {CACHE}\");\n    cfg_if::cfg_if! {\n        if #[cfg(unix)] { println!(\"unix\"); } else { println!(\"other\"); }\n    }\n}\n",
    );
    write(
        &dir.join(".cargo/config.toml"),
        &format!("[target.{TRIPLE}]\nrustflags = [\"--cfg\", \"from_the_sources_config\"]\n"),
    );
}

/// `Cargo.lock` for `dir`, written by the release's cargo. Missing the
/// network, a skip unless required.
fn lock(sysroot: &Path, dir: &Path) -> bool {
    let out = std::process::Command::new(sysroot.join("bin/cargo"))
        .args(["generate-lockfile", "--manifest-path"])
        .arg(dir.join("Cargo.toml"))
        .output()
        .expect("cargo");
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            !required("GAIA_REQUIRE_TOOLS"),
            "GAIA_REQUIRE_TOOLS is set, and the lock was not made: {error}"
        );
        println!("SKIPPED: no Cargo.lock without the network: {error}");
    }
    out.status.success()
}

#[test]
fn a_repository_is_vendored_from_its_lock_and_built_with_its_profile_and_flags() {
    if !sandbox_here() {
        return;
    }
    let Some(sysroot) = sysroot() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    repository(&src);
    if !lock(&sysroot, &src) {
        return;
    }
    let store = dir.path().join("store");
    let Some(image) = pull(&store) else {
        return;
    };
    let store_text = store.display().to_string();
    let toolchain = stored_tree(&store, &sysroot);
    let source = stored_tree(&store, &src);
    // A program the image does not have, found by its name on PATH: a
    // wrapper cargo runs the compiler through, which adds a cfg the source
    // refuses to compile without.
    let tools_dir = dir.path().join("tools");
    write(
        &tools_dir.join("mytool"),
        "#!/bin/sh\nexec \"$@\" --cfg from_the_tools_tree\n",
    );
    std::fs::set_permissions(
        tools_dir.join("mytool"),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("chmod");
    let tools = stored_tree(&store, &tools_dir);

    let vendor = gaia_build_rust::vendor(
        &store_text,
        toolchain.clone(),
        source.clone(),
        None,
        &Ctx::new(),
    )
    .expect("vendors");
    let opened = Store::open(&store).expect("store");
    let vendor_dir = vendor.object.path_in(&opened).expect("in store");
    let mut crates: Vec<String> = std::fs::read_dir(&vendor_dir)
        .expect("read")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    crates.sort();
    println!("vendored: {crates:?}");
    assert_eq!(crates, [".cargo-config.toml", "cfg-if-1.0.0"]);
    let config = std::fs::read_to_string(vendor_dir.join(".cargo-config.toml")).expect("config");
    println!("{config}");
    assert!(config.contains("directory = \"@vendor@\""), "{config}");

    // The same lock is found again: nothing is fetched twice.
    let again = gaia_build_rust::vendor(
        &store_text,
        toolchain.clone(),
        source.clone(),
        None,
        &Ctx::new(),
    )
    .expect("again");
    assert_eq!(again.object, vendor.object);

    // Offline, with the source's profile, and the source's flags kept.
    let (tree, artifacts) = build_rust(
        &store_text,
        BWRAP,
        image,
        toolchain,
        source,
        vendor,
        "svc",
        None,
        Some(&"service".to_string()),
        TRIPLE,
        None,
        Some(&"/src/tools/cc".to_string()),
        Some(&"TOOL_CACHE_DIR=/build/tool-cache\nRUSTC_WRAPPER=mytool\n".to_string()),
        Some(&tools),
        None,
        None,
        None,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect("builds with the service profile and the config's flag");
    let out = tree.object.path_in(&opened).expect("in store");
    let size = std::fs::metadata(out.join("bin/svc"))
        .expect("the binary")
        .len();
    println!("bin/svc: {size} bytes ({} artifacts)", artifacts.len());
    assert!(size > 0);
    // The compiler for the target, by the triple, and the component's own
    // variable: both reached the compiler (the program was built with them).
    let bytes = std::fs::read(out.join("bin/svc")).expect("read");
    for text in [
        "/src/tools/cc/aarch64-unknown-linux-musl",
        "/build/tool-cache",
    ] {
        assert!(
            bytes.windows(text.len()).any(|w| w == text.as_bytes()),
            "{text} is not in the binary"
        );
    }
}

#[test]
fn a_bad_env_line_or_a_reserved_name_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    write(&src.join("Cargo.toml"), "[package]\nname = \"svc\"\n");
    write(&src.join("Cargo.lock"), "version = 4\n");
    let store = dir.path().join("store");
    let tree = stored_tree(&store, &src);
    let toolchain = no_toolchain(&store);
    let run = |env: &str| {
        build_rust(
            &store.display().to_string(),
            BWRAP,
            tree.clone(),
            toolchain.clone(),
            tree.clone(),
            tree.clone(),
            "svc",
            None,
            None,
            TRIPLE,
            None,
            None,
            Some(&env.to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .expect_err("refused")
        .to_string()
    };
    if !sandbox_here() {
        return;
    }
    assert!(run("just words").contains("is not NAME=value"));
    assert!(run("PATH=/bin").contains("is not one a component sets"));
    assert!(run("CARGO_ENCODED_RUSTFLAGS=x").contains("is not one a component sets"));
}

#[test]
fn a_source_without_a_lock_is_refused_by_the_vendor_step() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    write(
        &src.join("Cargo.toml"),
        "[package]\nname = \"svc\"\nversion = \"0.1.0\"\n",
    );
    let store = dir.path().join("store");
    let source = stored_tree(&store, &src);
    let error = gaia_build_rust::vendor(
        &store.display().to_string(),
        no_toolchain(&store),
        source,
        None,
        &Ctx::new(),
    )
    .expect_err("no lock");
    assert!(error.to_string().contains("has no Cargo.lock"), "{error}");
}

/// One build of `app` from `src` in the store at `root/store`, with the
/// toolchain already there, clean or, with `dev`, a dev build with that warm
/// root. Gives each output file
/// (path, size, digest) and the text of the run logs it wrote.
fn build_from(
    root: &Path,
    toolchain: &Tree,
    image: &Tree,
    src: &Path,
    dev: Option<String>,
) -> (Vec<(String, u64, String)>, String) {
    let store = root.join("store");
    let logs = || -> Vec<PathBuf> {
        let mut all = Vec::new();
        for dir in std::fs::read_dir(root.join("logs"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if dir
                .file_name()
                .to_string_lossy()
                .starts_with("gaia.build.rust")
            {
                all.extend(
                    std::fs::read_dir(dir.path())
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.path()),
                );
            }
        }
        all
    };
    let before = logs();
    let vendor = root.join("vendor");
    vendored(&vendor);
    let (tree, _) = build_rust(
        &store.display().to_string(),
        BWRAP,
        image.clone(),
        toolchain.clone(),
        stored_tree(&store, src),
        stored_tree(&store, &vendor),
        "app",
        None,
        None,
        TRIPLE,
        Some(&"cortex-a55".to_string()),
        None,
        None,
        None,
        dev.as_ref(),
        None,
        None,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .expect("builds");
    let mut text = String::new();
    for log in logs() {
        if !before.contains(&log) {
            text.push_str(&std::fs::read_to_string(&log).expect("log"));
        }
    }
    let opened = Store::open(&store).expect("store");
    let out = tree.object.path_in(&opened).expect("in store");
    let bin = out.join("bin/app");
    let files = vec![(
        "bin/app".to_string(),
        std::fs::metadata(&bin).expect("size").len(),
        file_digest(&bin).expect("digest").to_string(),
    )];
    (files, text)
}

fn compiled(log: &str) -> Vec<String> {
    let mut names: Vec<String> = log
        .lines()
        .filter_map(|l| l.split("Compiling ").nth(1))
        .filter_map(|rest| rest.split_whitespace().next().map(String::from))
        .collect();
    names.sort();
    names
}

/// A dev build keeps its cargo target: a second dev build after a change
/// compiles what the change touches and not the dependency, even when the
/// changed file comes with an older time (as an exported revision has); its
/// binary is the clean build's byte for byte; and a clean build after it
/// compiles everything, from an empty target, finding nothing of the dev
/// build's in the store.
#[test]
fn a_dev_build_keeps_its_target_and_a_clean_build_never_sees_it() {
    if !sandbox_here() {
        return;
    }
    let verdict = verdict("dev-build");
    if verdict.reused() {
        return;
    }
    let Some(sysroot) = sysroot() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let Some(image) = pull(&root.join("store")) else {
        return;
    };
    let src = root.join("src");
    workspace(&src);
    let warm = root.join("dev-cargo");
    let inner = || Some(warm.display().to_string());
    let toolchain = stored_tree(&root.join("store"), &sysroot);
    let (_, first) = build_from(root, &toolchain, &image, &src, inner());
    assert_eq!(compiled(&first), ["app", "shout", "tiny"], "{first}");
    assert_eq!(
        warm.read_dir().expect("warm").count(),
        1,
        "one warm directory"
    );

    // The library changes: the same length, and a time an hour old.
    let lib = src.join("shout/src/lib.rs");
    let text = std::fs::read_to_string(&lib)
        .expect("read")
        .replace("\"!\"", "\"?\"");
    std::fs::write(&lib, text).expect("write");
    std::fs::File::options()
        .write(true)
        .open(&lib)
        .expect("open")
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .expect("set");
    let (dev, second) = build_from(root, &toolchain, &image, &src, inner());
    assert_eq!(
        compiled(&second),
        ["app", "shout"],
        "the dependency is reused, the changed crate and what uses it are not: {second}"
    );

    // With the source's profile (what `--verify` asks for): a warm
    // directory of its own, and the clean build's bytes.
    let source = format!(
        "{}{}",
        gaia_build_rust::warm::SOURCE_PROFILE,
        warm.display()
    );
    let (verified, third) = build_from(root, &toolchain, &image, &src, Some(source));
    assert_eq!(compiled(&third), ["app", "shout", "tiny"], "{third}");
    assert_eq!(
        warm.read_dir().expect("warm").count(),
        2,
        "the source's profile is not the dev profile's target"
    );

    // Clean, in the same store: everything compiled.
    let (clean, fourth) = build_from(root, &toolchain, &image, &src, None);
    assert_eq!(compiled(&fourth), ["app", "shout", "tiny"], "{fourth}");
    assert_eq!(
        verified, clean,
        "the source's profile is the clean build's binary"
    );
    assert_ne!(
        dev, clean,
        "the dev profile (no LTO, 16 units) is not the code a clean build ships"
    );
    verdict.passed();
}

/// A git dependency whose repository the URL does not give (a private one:
/// here a host that does not exist) is vendored from a clone on this
/// machine named for that URL, at the commit `Cargo.lock` records, with no
/// network. Without the clone the same lock is not vendored. A clone that
/// does not have the commit is passed over for one that has.
#[test]
fn a_git_dependency_is_vendored_from_a_clone_on_this_machine() {
    let Some(sysroot) = sysroot() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let git = |at: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(at)
            .args([
                "-c",
                "user.name=gaia",
                "-c",
                "user.email=gaia@example.invalid",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    // The dependency's repository: the commit the lock names is not the tip
    // of its branch, so it is asked for by its id.
    let dep = dir.path().join("clones/privdep");
    write(
        &dep.join("Cargo.toml"),
        "[package]\nname = \"privdep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&dep.join("src/lib.rs"), "pub const ANSWER: u32 = 42;\n");
    git(&dep, &["init", "--quiet"]);
    git(&dep, &["add", "-A"]);
    git(&dep, &["commit", "--quiet", "-m", "one"]);
    let commit = git(&dep, &["rev-parse", "HEAD"]);
    write(&dep.join("src/lib.rs"), "pub const ANSWER: u32 = 43;\n");
    git(&dep, &["commit", "--quiet", "-am", "two"]);
    // Another clone given for the same URL, without that commit.
    let other = dir.path().join("clones/other");
    write(&other.join("README"), "not it\n");
    git(&other, &["init", "--quiet"]);
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "--quiet", "-m", "other"]);

    let url = "https://private.invalid/org/privdep.git";
    let src = dir.path().join("src");
    write(
        &src.join("Cargo.toml"),
        &format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nprivdep = {{ git = \"{url}\", rev = \"{commit}\" }}\n"
        ),
    );
    write(
        &src.join("src/main.rs"),
        "fn main() {\n    println!(\"{}\", privdep::ANSWER);\n}\n",
    );
    write(
        &src.join("Cargo.lock"),
        &format!(
            "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"privdep\",\n]\n\n[[package]]\nname = \"privdep\"\nversion = \"0.1.0\"\nsource = \"git+{url}?rev={commit}#{commit}\"\n"
        ),
    );
    let store = dir.path().join("store");
    let store_text = store.display().to_string();
    let toolchain = stored_tree(&store, &sysroot);
    let source = stored_tree(&store, &src);

    // No clone: the URL is all there is, and it gives nothing.
    let why = gaia_build_rust::vendor(
        &store_text,
        toolchain.clone(),
        source.clone(),
        None,
        &Ctx::new(),
    )
    .expect_err("no such host");
    println!("without the clone: {why}");

    let clones =
        serde_json::json!({ url: [other.display().to_string(), dep.display().to_string()] })
            .to_string();
    let vendor = gaia_build_rust::vendor(
        &store_text,
        toolchain.clone(),
        source.clone(),
        Some(&clones),
        &Ctx::new(),
    )
    .expect("vendors from the clone");
    let opened = Store::open(&store).expect("store");
    let vendor_dir = vendor.object.path_in(&opened).expect("in store");
    assert_eq!(
        std::fs::read_to_string(vendor_dir.join("privdep-0.1.0/src/lib.rs")).expect("the crate"),
        "pub const ANSWER: u32 = 42;\n",
        "the commit the lock records, not the branch's tip"
    );
    let config = std::fs::read_to_string(vendor_dir.join(".cargo-config.toml")).expect("config");
    println!("{config}");
    assert!(config.contains(url), "{config}");
    assert!(config.contains("directory = \"@vendor@\""), "{config}");
    assert!(
        !config.contains(&dep.display().to_string()),
        "the clone's path is not in the tree: {config}"
    );
}

/// The most compilers that ran at once in a log of `start` and `end` lines.
fn most_running(log: &str) -> usize {
    let (mut running, mut most) = (0usize, 0usize);
    for line in log.lines() {
        if line.starts_with("start") {
            running += 1;
            most = most.max(running);
        } else if line.starts_with("end") {
            running = running.saturating_sub(1);
        }
    }
    most
}

/// A workspace of six library crates that need nothing of each other, so a
/// cargo left to itself compiles them all at once.
fn six_crates(dir: &Path) {
    let names = ["a", "b", "c", "d", "e", "f"];
    write(
        &dir.join("Cargo.toml"),
        &format!(
            "[workspace]\nresolver = \"2\"\nmembers = [{}]\n",
            names.map(|n| format!("\"{n}\"")).join(", ")
        ),
    );
    for name in names {
        write(
            &dir.join(name).join("Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
        write(
            &dir.join(name).join("src/lib.rs"),
            "pub fn answer() -> u32 {\n    42\n}\n",
        );
    }
}

/// Builds the workspace at `source` with the release's cargo in a step of
/// its own, every rustc started through a wrapper that writes its start
/// and its end to `log`. With `pool`, the cargo is given it as a sandboxed
/// build's is: the jobserver in `CARGO_MAKEFLAGS`, its first job held by
/// the step.
fn cargo_in_a_step(
    store: &Path,
    sysroot: &Path,
    source: &Path,
    wrapper: &Path,
    log: &Path,
    pool: Option<&std::sync::Arc<gaia_step::jobs::Pool>>,
) {
    use gaia_step::{KeyBuilder, Step, StepError, Tool};
    let store = Store::open(store).expect("store");
    let cx = Ctx::new();
    let key = KeyBuilder::new("test.cargo", 1)
        .config("source", source.display().to_string())
        .finish();
    Step::new(&store, &cx, "test.cargo", key)
        .look_up_or_make(&[("out", Path::new("out"))], |work| {
            let fail = |e: std::io::Error| StepError::body("test.cargo", e);
            let dir = work.dir().to_path_buf();
            std::fs::create_dir_all(dir.join("out")).map_err(fail)?;
            let mut tool = Tool::new(sysroot.join("bin/cargo"))
                .args(["build", "--offline", "--manifest-path"])
                .arg(source.join("Cargo.toml"))
                .env("PATH", format!("{}/bin:/usr/bin:/bin", sysroot.display()))
                .env("HOME", dir.join("home"))
                .env("CARGO_HOME", dir.join("cargo-home"))
                .env("CARGO_TARGET_DIR", dir.join("target"))
                .env("CARGO_TERM_COLOR", "never")
                .env("RUSTC_WRAPPER", wrapper)
                .env("JOBS_LOG", log);
            if let Some(pool) = pool {
                let client = pool.client().map_err(fail)?;
                tool = tool.env("CARGO_MAKEFLAGS", client.makeflags()).jobs(client);
            }
            work.run(&tool)?;
            Ok(())
        })
        .expect("cargo builds the workspace");
}

/// Two cargo builds at once take their jobs from one pool. Each has six
/// crates it could compile at once; in a pool of three jobs the compilers
/// running, over both, are never more than three, and more than one, so it
/// is the pool they run by. A cargo with no pool is not held to it.
#[test]
fn two_cargos_share_one_pool_of_jobs() {
    let Some(sysroot) = sysroot() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let wrapper = dir.path().join("rustc-wrapper");
    write(
        &wrapper,
        "#!/bin/sh\necho start >> \"$JOBS_LOG\"\nsleep 0.2\n\"$@\"\nstatus=$?\necho end >> \"$JOBS_LOG\"\nexit $status\n",
    );
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    for workspace in ["one", "two", "alone"] {
        six_crates(&dir.path().join(workspace));
    }
    let store = dir.path().join("store");
    let pool = std::sync::Arc::new(gaia_step::jobs::Pool::new(3).expect("a pool"));
    // A directory of its own: a tool writes nothing in the store's parents.
    std::fs::create_dir(dir.path().join("log")).expect("mkdir");
    let log = dir.path().join("log/pool.log");
    std::thread::scope(|scope| {
        for workspace in ["one", "two"] {
            let (store, sysroot, wrapper, log, pool) = (&store, &sysroot, &wrapper, &log, &pool);
            let source = dir.path().join(workspace);
            scope.spawn(move || {
                cargo_in_a_step(store, sysroot, &source, wrapper, log, Some(pool));
            });
        }
    });
    let lines = std::fs::read_to_string(&log).expect("the log");
    let most = most_running(&lines);
    let compiled = lines.lines().filter(|l| l.starts_with("end")).count();
    println!(
        "two cargos of six crates in a pool of three: {most} compilers at once, {compiled} run"
    );
    assert!(compiled >= 12, "every crate was compiled: {lines}");
    assert!(most <= 3, "{most} compilers at once in a pool of three");
    assert!(
        most > 1,
        "{most} compiler at once: the cargos did not take the pool"
    );
    assert_eq!(pool.free(), 3, "every job was given back");

    // With no pool, a cargo runs as many as it has processors for.
    let log = dir.path().join("log/alone.log");
    cargo_in_a_step(
        &store,
        &sysroot,
        &dir.path().join("alone"),
        &wrapper,
        &log,
        None,
    );
    let most = most_running(&std::fs::read_to_string(&log).expect("the log"));
    println!("one cargo of six crates with no pool: {most} compilers at once");
}
