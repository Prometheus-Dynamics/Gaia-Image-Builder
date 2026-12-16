//! `gaia.build.make`: a Makefile run in a stand-in image (this machine's
//! `make` and `sh` with their libraries), sandboxed. Skipped where no
//! sandbox can run.

use daedalus_cpu_author::FanIn;
use gaia_build_make::build_make;
use gaia_step::{Ctx, Store};
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::path::{Path, PathBuf};

const BWRAP: &str = "/usr/bin/bwrap";

/// Whether a sandbox can run here.
fn available() -> bool {
    let ok = Path::new(BWRAP).exists()
        && std::process::Command::new(BWRAP)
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

/// A root filesystem in `dir` with `programs` (each at the path given)
/// and every library they load, each at the path it has here.
fn make_root(dir: &Path, programs: &[(&str, &str)]) {
    let place = |from: &Path, at: &Path| {
        let to = dir.join(at.strip_prefix("/").expect("absolute"));
        if !to.exists() {
            std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
            gaia_store::copy_file(from, &to).expect("copy");
        }
    };
    for (name, at) in programs {
        let program = std::fs::canonicalize(format!("/usr/bin/{name}")).expect("a program");
        place(&program, Path::new(at));
        let listed = std::process::Command::new("ldd")
            .arg(&program)
            .output()
            .expect("ldd");
        for line in String::from_utf8_lossy(&listed.stdout).lines() {
            for word in line.split_whitespace().filter(|w| w.starts_with('/')) {
                let library = Path::new(word);
                place(&std::fs::canonicalize(library).expect("a library"), library);
            }
        }
    }
}

const PROGRAMS: [(&str, &str); 4] = [
    ("make", "/usr/bin/make"),
    ("sh", "/bin/sh"),
    ("cat", "/bin/cat"),
    ("mkdir", "/bin/mkdir"),
];

/// Joins a file of the source `lib` and one of the build source, and
/// writes what the build was told.
const MAKEFILE: &str = "all:\n\tmkdir -p $(OUT)/bin\n\tcat $(DEPS)/lib/a.txt $(SRC)/b.txt > $(OUT)/bin/joined\n\techo \"$(SOURCE_DATE_EPOCH) $(LC_ALL) $$PWD\" > $(OUT)/env\n\nother:\n\tmkdir -p $(OUT)\n\techo other > $(OUT)/other\n\nnothing:\n\t:\n";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let store = root.join("store").display().to_string();
        Self {
            _dir: dir,
            root,
            store,
        }
    }

    fn tree(&self, name: &str, files: &[(&str, &str)]) -> Tree {
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir).expect("mkdir");
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, text).expect("write");
        }
        self.put(&dir)
    }

    fn put(&self, dir: &Path) -> Tree {
        let store = Store::open(&self.store).expect("store");
        Tree {
            object: store.put_tree(dir).expect("put").into(),
            entries: Vec::new(),
        }
    }

    fn image(&self, programs: &[(&str, &str)], name: &str) -> Tree {
        let dir = self.root.join(name);
        if !dir.exists() {
            make_root(&dir, programs);
        }
        self.put(&dir)
    }

    fn source(&self) -> Tree {
        self.tree("src", &[("Makefile", MAKEFILE), ("b.txt", "from src\n")])
    }

    fn build(
        &self,
        source: Tree,
        deps: &[Tree],
        names: &str,
        targets: &str,
    ) -> Result<(PathBuf, usize), String> {
        self.build_with(source, deps, names, targets, Extra::default())
            .map(|(out, artifacts, _)| (out, artifacts))
    }

    /// [`Fixture::build`] with `env`, `outputs` and `fixed`; also the
    /// digest of the tree made.
    fn build_with(
        &self,
        source: Tree,
        deps: &[Tree],
        names: &str,
        targets: &str,
        extra: Extra,
    ) -> Result<(PathBuf, usize, String), String> {
        let deps: Vec<Option<Tree>> = deps.iter().cloned().map(Some).collect();
        let (tree, artifacts) = build_make(
            &self.store,
            BWRAP,
            self.image(&PROGRAMS, "image"),
            extra.config.as_ref(),
            source,
            FanIn::values(&deps),
            Some(&names.to_string()),
            Some(&targets.to_string()),
            extra.env.as_ref(),
            extra.outputs.as_ref(),
            extra.fixed.as_ref(),
            &Ctx::new(),
        )
        .map_err(|e| e.to_string())?;
        let store = Store::open(&self.store).expect("store");
        let object = tree.object.object_ref().expect("stored");
        Ok((
            store.path(&object),
            artifacts.len(),
            object.digest.to_string(),
        ))
    }
}

/// The inputs a plain build leaves out.
#[derive(Default)]
struct Extra {
    env: Option<String>,
    outputs: Option<String>,
    fixed: Option<String>,
    config: Option<Artifact>,
}

#[test]
fn a_makefile_builds_from_its_sources_by_name_into_out() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let lib = f.tree("lib", &[("a.txt", "from lib\n")]);
    let (out, artifacts) = f.build(f.source(), &[lib], "lib", "").expect("built");
    let read = |p: &str| std::fs::read_to_string(out.join(p)).expect(p);
    assert_eq!(read("bin/joined"), "from lib\nfrom src\n");
    assert_eq!(read("env"), "0 C /work/build\n");
    assert_eq!(artifacts, 2, "each file of $(OUT) is an artifact");
    // The build directory and home are not kept.
    let mut names: Vec<_> = std::fs::read_dir(&out)
        .expect("out")
        .map(|e| e.expect("entry").file_name().into_string().expect("utf-8"))
        .collect();
    names.sort();
    assert_eq!(names, ["bin", "env"]);

    // A target given is the one made.
    let lib = f.tree("lib", &[("a.txt", "from lib\n")]);
    let (out, _) = f.build(f.source(), &[lib], "lib", "other").expect("built");
    assert_eq!(
        std::fs::read_to_string(out.join("other")).expect("other"),
        "other\n"
    );

    // Another source's bytes are another build.
    let lib2 = f.tree("lib2", &[("a.txt", "changed\n")]);
    let (out, _) = f.build(f.source(), &[lib2], "lib", "").expect("built");
    assert_eq!(
        std::fs::read_to_string(out.join("bin/joined")).expect("joined"),
        "changed\nfrom src\n"
    );
}

#[test]
fn a_make_build_is_refused_what_it_cannot_run() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let lib = || f.tree("lib", &[("a.txt", "x\n")]);
    let refused = |result: Result<(PathBuf, usize), String>, why: &str| {
        let error = result.expect_err(why);
        assert!(error.contains(why), "{error}");
    };
    refused(
        f.build(f.source(), &[lib()], "", ""),
        "1 sources are given and 0 names for them",
    );
    refused(
        f.build(f.source(), &[lib()], "../lib", ""),
        "`../lib` is not a source name",
    );
    refused(
        f.build(f.source(), &[lib()], "lib", "-j9"),
        "target `-j9` is a flag",
    );
    refused(
        f.build(f.tree("bare", &[("b.txt", "x")]), &[lib()], "lib", ""),
        "the build source has no Makefile",
    );
    refused(
        f.build(f.source(), &[lib()], "lib", "nothing"),
        "the Makefile put nothing under $(OUT)",
    );
    // An image with no make of its own.
    let deps = [Some(lib())];
    let error = build_make(
        &f.store,
        BWRAP,
        f.image(&PROGRAMS[1..], "no-make"),
        None,
        f.source(),
        FanIn::values(&deps),
        Some(&"lib".to_string()),
        None,
        None,
        None,
        None,
        &Ctx::new(),
    )
    .map(|_| ())
    .expect_err("no make");
    assert!(
        error.to_string().contains("the image has no /usr/bin/make"),
        "{error}"
    );
}

/// Writes what it was given in the environment, and declares outputs.
const ENV_MAKEFILE: &str =
    "all:\n\tmkdir -p $(OUT)/doc\n\techo \"$$GREETING $(GREETING) $$OUT\" > $(OUT)/doc/greeting\n";

#[test]
fn a_make_build_takes_env_after_its_own_and_checks_its_declared_outputs() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let source = || f.tree("env-src", &[("Makefile", ENV_MAKEFILE)]);
    let extra = |env: &str, outputs: &str| Extra {
        env: Some(env.into()),
        outputs: Some(outputs.into()),
        ..Extra::default()
    };
    let (out, _, _) = f
        .build_with(
            source(),
            &[],
            "",
            "",
            extra(r#"{"GREETING":"hi"}"#, r#"["doc/greeting", "doc"]"#),
        )
        .expect("built");
    assert_eq!(
        std::fs::read_to_string(out.join("doc/greeting")).expect("greeting"),
        "hi hi /work/out\n",
        "the variable reaches the Makefile and its commands; OUT stays Gaia's"
    );

    let error = f
        .build_with(
            source(),
            &[],
            "",
            "",
            extra("{}", r#"["doc/greeting", "doc/manual.pdf"]"#),
        )
        .expect_err("a declared output is missing");
    assert!(
        error.contains("the Makefile did not make $(OUT)/doc/manual.pdf, a declared output"),
        "{error}"
    );

    for reserved in ["OUT", "SRC", "DEPS", "PATH"] {
        let error = f
            .build_with(
                source(),
                &[],
                "",
                "",
                extra(&format!(r#"{{"{reserved}":"/x"}}"#), "[]"),
            )
            .expect_err("a reserved name");
        assert!(error.contains(reserved), "{error}");
    }
    let error = f
        .build_with(source(), &[], "", "", extra("{}", r#"["../up"]"#))
        .expect_err("an output outside $(OUT)");
    assert!(error.contains("../up"), "{error}");
}

/// What a build sees of the network and the resolver, a value new on
/// every run and one that never changes.
const NET_MAKEFILE: &str = "all:\n\tmkdir -p $(OUT)\n\tcat /proc/net/dev > $(OUT)/net\n\tcat /proc/sys/kernel/random/uuid > $(OUT)/nonce\n\techo same > $(OUT)/same\n\t-cat /etc/resolv.conf > $(OUT)/resolv\n";

/// The interfaces `/proc/net/dev` lists.
fn interfaces(text: &str) -> Vec<String> {
    text.lines()
        .skip(2)
        .filter_map(|line| line.split(':').next())
        .map(|name| name.trim().to_string())
        .collect()
}

#[test]
fn only_a_prefetch_has_the_network_and_its_result_must_match_the_lock() {
    if !available() {
        return;
    }
    let host = interfaces(&std::fs::read_to_string("/proc/net/dev").expect("net"));
    let f = Fixture::new();
    let source = || f.tree("net-src", &[("Makefile", NET_MAKEFILE)]);
    let fixed = |fixed: &str| Extra {
        fixed: Some(fixed.into()),
        ..Extra::default()
    };
    let net = |out: &Path| interfaces(&std::fs::read_to_string(out.join("net")).expect("net"));

    // An offline step: a network namespace of its own, with only lo.
    let (out, _, _) = f
        .build_with(source(), &[], "", "", Extra::default())
        .expect("built");
    assert_eq!(net(&out), ["lo"], "an offline step has no network");
    let resolv = |out: &Path| std::fs::read(out.join("resolv")).expect("resolv");
    assert!(resolv(&out).is_empty(), "nor this machine's resolver");

    // A prefetch being recorded shares this machine's network, and runs
    // anew each time it is recorded.
    let (out, _, first) = f
        .build_with(source(), &[], "", "", fixed("record"))
        .expect("recorded");
    assert_eq!(net(&out), host, "a prefetch has the network");
    assert_eq!(
        resolv(&out),
        std::fs::read("/etc/resolv.conf").expect("this machine's resolv.conf"),
        "a prefetch resolves names as this machine does"
    );
    let (_, _, second) = f
        .build_with(source(), &[], "", "", fixed("record"))
        .expect("recorded");
    assert_ne!(first, second, "recording runs the prefetch again");

    // Locked to the second: kept under its key, it matches.
    f.build_with(source(), &[], "", "", fixed(&second))
        .expect("matches the lock");

    // Locked to the first, while the step's key holds the second: what it
    // made has changed, and the error says both and which files differ (the
    // first tree is still in the store).
    let error = f
        .build_with(source(), &[], "", "", fixed(&first))
        .expect_err("a drifted prefetch");
    assert!(
        error.contains(&format!("the prefetch made {second}")),
        "{error}"
    );
    assert!(
        error.contains(&format!("the lock records {first}")),
        "{error}"
    );
    assert!(
        error.contains("nonce"),
        "the differing file is named: {error}"
    );
    assert!(
        !error.contains("  same"),
        "a file that is the same is not: {error}"
    );
    assert!(error.contains("gaia lock --update"), "{error}");

    let error = f
        .build_with(source(), &[], "", "", fixed("sha256:nope"))
        .expect_err("not a digest");
    assert!(error.contains("is not a sha256 digest"), "{error}");
}

/// An image config whose `Env` sets `PATH`, a variable of the image's own,
/// one Gaia sets and one the component sets too.
const CONFIG: &str = r#"{"architecture":"amd64","config":{"Env":["PATH=/opt/bin:/usr/bin:/bin","FROM_IMAGE=image","LC_ALL=xx_XX","BOTH=image"]}}"#;

/// Writes what the Makefile was given.
const VARS_MAKEFILE: &str =
    "all:\n\tmkdir -p $(OUT)\n\techo \"$$PATH $$FROM_IMAGE $$LC_ALL $$BOTH\" > $(OUT)/vars\n";

#[test]
fn the_environment_is_the_images_then_gaias_then_the_components() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let source = || f.tree("vars-src", &[("Makefile", VARS_MAKEFILE)]);
    let config = |text: &str, name: &str| {
        let path = f.root.join(name);
        std::fs::write(&path, text).expect("write");
        let store = Store::open(&f.store).expect("store");
        Artifact {
            kind: ArtifactKind::Config,
            object: store.put_file(&path).expect("put").into(),
        }
    };
    let vars = |extra: Extra| {
        let (out, _, digest) = f.build_with(source(), &[], "", "", extra).expect("built");
        (
            std::fs::read_to_string(out.join("vars")).expect("vars"),
            digest,
        )
    };
    let (given, _) = vars(Extra {
        env: Some(r#"{"BOTH":"component"}"#.into()),
        config: Some(config(CONFIG, "config.json")),
        ..Extra::default()
    });
    assert_eq!(
        given, "/opt/bin:/usr/bin:/bin image C component\n",
        "the image's PATH and its own variable; Gaia's LC_ALL; the component's BOTH"
    );

    // No config, or one with no PATH: /usr/bin:/bin.
    let (plain, _) = vars(Extra::default());
    assert_eq!(plain, "/usr/bin:/bin  C \n");
    let (no_path, _) = vars(Extra {
        config: Some(config(
            r#"{"config":{"Env":["FROM_IMAGE=image"]}}"#,
            "no-path.json",
        )),
        ..Extra::default()
    });
    assert_eq!(no_path, "/usr/bin:/bin image C \n");
    let (no_env, _) = vars(Extra {
        config: Some(config(r#"{"config":{}}"#, "no-env.json")),
        ..Extra::default()
    });
    assert_eq!(no_env, "/usr/bin:/bin  C \n");

    // The component still may not set PATH.
    let error = f
        .build_with(
            source(),
            &[],
            "",
            "",
            Extra {
                env: Some(r#"{"PATH":"/x"}"#.into()),
                config: Some(config(CONFIG, "config.json")),
                ..Extra::default()
            },
        )
        .expect_err("PATH is Gaia's");
    assert!(error.contains("PATH"), "{error}");
}

/// The config is in the step's key: another config, another build, even
/// when what it gives the Makefile is the same.
#[test]
fn the_images_config_is_in_the_key() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let source = || {
        f.tree(
            "key-src",
            &[(
                "Makefile",
                "all:\n\tmkdir -p $(OUT)\n\tcat /proc/sys/kernel/random/uuid > $(OUT)/nonce\n",
            )],
        )
    };
    let config = |text: &str, name: &str| {
        let path = f.root.join(name);
        std::fs::write(&path, text).expect("write");
        let store = Store::open(&f.store).expect("store");
        Artifact {
            kind: ArtifactKind::Config,
            object: store.put_file(&path).expect("put").into(),
        }
    };
    let made = |config: Option<Artifact>| {
        f.build_with(
            source(),
            &[],
            "",
            "",
            Extra {
                config,
                ..Extra::default()
            },
        )
        .expect("built")
        .2
    };
    let a = made(Some(config(r#"{"config":{"Env":["A=1"]}}"#, "a.json")));
    assert_eq!(
        made(Some(config(r#"{"config":{"Env":["A=1"]}}"#, "a2.json"))),
        a,
        "the same config: kept"
    );
    let b = made(Some(config(
        r#"{"config":{"Env":["A=1"]},"created":"x"}"#,
        "b.json",
    )));
    assert_ne!(a, b, "another config: made again");
}
