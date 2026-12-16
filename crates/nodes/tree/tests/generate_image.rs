//! `gaia.generate.image`: an image written by a tool from a payload, with a
//! shell script as the tool, in the sandbox (its root made here, as for
//! `gaia.generate`). Skipped where no sandbox can run.

use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, Store, logs_dir, step_records};
use gaia_tree::{generate_image, generate_tree, unknown_image_tokens};
use gaia_types::Tree;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// The stand-in tool:
/// `img fit DESCRIPTION PAYLOAD` prints `role bytes` per payload file, and
/// fails when a file is over 16 bytes;
/// `img write DESCRIPTION PAYLOAD SLOT SIZE OUT [short]` writes SIZE bytes:
/// a header line, then zeros;
/// `img verify OUT WORD` fails when the header does not begin with WORD.
const TOOL: &str = r#"#!/bin/sh
set -e
case "$1" in
fit)
  for f in "$3"/*; do
    n=$(wc -c < "$f")
    echo "$(basename "$f") $n"
    if [ "$n" -gt 16 ]; then echo "$(basename "$f") is over its bay" >&2; exit 3; fi
  done ;;
write)
  echo "wrote slot $4"
  head -c "$5" /dev/zero > "$6"
  printf 'board %s slot %s kernel %s\n' "$(cat "$2")" "$4" "$(cat "$3/kernel")" | dd of="$6" conv=notrunc 2>/dev/null
  if [ "$7" = "short" ]; then head -c 10 /dev/zero > "$6"; fi ;;
verify)
  head -c 5 "$2" | grep -q "$3" && echo "read back ok" ;;
fit-extra)
  # fit-extra DESCRIPTION PAYLOAD [--extra-file SRC:DEST ...]
  desc=$2; payload=$3; shift 3
  for f in "$payload"/*; do
    n=$(wc -c < "$f")
    echo "$(basename "$f") $n"
  done
  while [ $# -gt 0 ]; do
    case "$1" in
      --extra-file)
        pair=$2; src=${pair%%:*}; dest=${pair#*:}
        n=$(wc -c < "$src")
        echo "extra $dest $n"
        shift 2 ;;
      *) echo "unknown $1" >&2; exit 2 ;;
    esac
  done ;;
write-extra)
  # write-extra DESCRIPTION PAYLOAD SLOT SIZE OUT [--extra-file SRC:DEST ...]
  desc=$2; payload=$3; slot=$4; size=$5; out=$6; shift 6
  echo "wrote slot $slot"
  head -c "$size" /dev/zero > "$out"
  {
    printf 'board %s slot %s kernel %s\n' "$(cat "$desc")" "$slot" "$(cat "$payload/kernel")"
    while [ $# -gt 0 ]; do
      case "$1" in
        --extra-file)
          pair=$2; src=${pair%%:*}; dest=${pair#*:}
          printf 'extra %s=%s\n' "$dest" "$(cat "$src")"
          shift 2 ;;
        *) echo "unknown $1" >&2; exit 2 ;;
      esac
    done
  } | dd of="$out" conv=notrunc 2>/dev/null ;;
verify-extra)
  # verify-extra OUT WORD [--extra-file SRC:DEST ...]
  out=$2; word=$3; shift 3
  head -c 5 "$out" | grep -q "$word"
  while [ $# -gt 0 ]; do
    case "$1" in
      --extra-file)
        pair=$2; dest=${pair#*:}
        grep -q "extra $dest=" "$out"
        echo "verified extra $dest"
        shift 2 ;;
      *) echo "unknown $1" >&2; exit 2 ;;
    esac
  done
  echo "read back ok" ;;
write-dir)
  # write-dir OUT EXTRA_DIR SIZE
  out=$2; dir=$3; size=$4
  head -c "$size" /dev/zero > "$out"
  {
    printf 'dir\n'
    for f in "$dir"/*; do
      printf '%s=%s\n' "$(basename "$f")" "$(cat "$f")"
    done
  } | dd of="$out" conv=notrunc 2>/dev/null
  echo "wrote dir" ;;
bundle)
  # bundle OUT PAYLOAD ROOTFS TABLE PRODUCT VERSION [--key FILE --expect ID] [--payload-out DIR] [--from FILE]
  out=$2; payload=$3; rootfs=$4; table=$5; product=$6; version=$7; shift 7
  key=; expect=; pout=; from=
  while [ $# -gt 0 ]; do
    case "$1" in
      --key) key=$2; shift 2 ;;
      --expect) expect=$2; shift 2 ;;
      --payload-out) pout=$2; shift 2 ;;
      --from) from=$2; shift 2 ;;
      *) echo "unknown $1" >&2; exit 2 ;;
    esac
  done
  # What the sandbox holds of a key: the place a key was bound at.
  if [ -e /signing-key ]; then echo "key in sandbox: yes"; else echo "key in sandbox: no"; fi
  # A real bundle, as the tool writes it unsigned.
  if [ -n "$from" ]; then cp "$from" "$out"; exit 0; fi
  if [ -n "$key" ] && [ "$expect" != "key-$(cat "$key" | wc -c)" ] && [ "$expect" != "any" ]; then
    echo "the key file is not the key the build expects ($expect)" >&2; exit 4
  fi
  {
    printf 'product %s version %s\n' "$product" "$version"
    printf 'kernel %s\n' "$(cat "$payload/kernel")"
    printf 'rootfs %s bytes\n' "$(wc -c < "$rootfs")"
    printf 'table %s\n' "$(cat "$table")"
    if [ -n "$key" ]; then printf 'signed with %s\n' "$(cat "$key")"; else echo unsigned; fi
  } > "$out"
  if [ -n "$pout" ]; then
    mkdir "$pout"
    cp "$payload/kernel" "$pout/kernel"
    printf '%s roothash=abc\n' "$(cat "$payload/cmdline")" > "$pout/cmdline"
  fi ;;
install)
  # install BUNDLE SLOT OUT [none]: the slot installed in a new directory
  if [ "$4" = "" ]; then exit 2; fi
  if [ "$5" = "none" ]; then exit 0; fi
  mkdir "$4"; mkdir "$4/slots"
  cp "$2" "$4/slots/$3.bundle"
  echo "installed $3" ;;
checkinstall)
  # checkinstall OUT SLOT
  grep -q "^product " "$2/slots/$3.bundle" && echo "install ok" ;;
datapart)
  # datapart BUNDLE BOOT KEYS TIME SIZE OUT FIRMWARE: what the run was given, in OUT
  mkdir "$7"
  for f in "$8"/*; do echo "${f##*/}"; done > "$7/firmware"
  cp "$2" "$7/bundle"; cp "$3" "$7/boot"; cp "$4" "$7/keys"
  printf '%s %s\n' "$5" "$6" > "$7/stamp"
  echo "data for $6 bytes" ;;
runtool)
  # runtool PROGRAM OUT: what the other component's program says, in OUT
  mkdir "$3"
  "$2" > "$3/said" ;;
checkdata)
  # checkdata OUT BOOT
  [ "$(cat "$2/boot")" = "$(cat "$3")" ] && echo "data ok" ;;
checksigned)
  # checksigned OUT --pubkey FILE: a tar whose second member is slot.sig
  [ "$(dd if="$2" bs=1 skip=2048 count=8 2>/dev/null)" = "slot.sig" ] && grep -q "public" "$4" && echo "signature there" ;;
checkbundle)
  # checkbundle OUT [--pubkey FILE]
  grep -q "^product " "$2"
  if [ "$3" = "--pubkey" ]; then grep -q "public" "$4"; fi ;;
esac
"#;

const BWRAP: &str = "/usr/bin/bwrap";

/// Whether a sandbox can run here.
fn available() -> bool {
    let ok = std::path::Path::new(BWRAP).exists()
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

/// A root filesystem in `dir` with `/bin/sh`, the programs the stand-in
/// tool runs, and every library they load, each at the path it has here.
fn make_root(dir: &std::path::Path) {
    let place = |from: &std::path::Path, at: &std::path::Path| {
        let to = dir.join(at.strip_prefix("/").expect("absolute"));
        if !to.exists() {
            std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
            gaia_store::copy_file(from, &to).expect("copy");
        }
    };
    for name in [
        "sh", "cat", "head", "wc", "dd", "grep", "basename", "mkdir", "cp",
    ] {
        let program = std::fs::canonicalize(format!("/usr/bin/{name}")).expect("a program");
        place(&program, std::path::Path::new(&format!("/bin/{name}")));
        let listed = std::process::Command::new("ldd")
            .arg(&program)
            .output()
            .expect("ldd");
        for line in String::from_utf8_lossy(&listed.stdout).lines() {
            // `name => /path (addr)` or `/path (addr)`.
            for word in line.split_whitespace().filter(|word| word.starts_with('/')) {
                let library = std::path::Path::new(word);
                let real = std::fs::canonicalize(library).expect("a library");
                place(&real, library);
            }
        }
    }
}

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

    fn tree(&self, name: &str, files: &[(&str, &str, u32)]) -> Tree {
        let dir = self.root.join(name);
        for (path, text, mode) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, text).expect("write");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(*mode)).expect("chmod");
        }
        let store = Store::open(&self.store).expect("store");
        Tree {
            object: store.put_tree(&dir).expect("put").into(),
            entries: Vec::new(),
        }
    }

    fn root(&self) -> Tree {
        let dir = self.root.join("rootfs");
        if !dir.exists() {
            make_root(&dir);
            // The tool reads zeros from the sandbox's /dev.
        }
        let store = Store::open(&self.store).expect("store");
        Tree {
            object: store.put_tree(&dir).expect("put").into(),
            entries: Vec::new(),
        }
    }

    /// The image's bytes and the report, for a payload whose kernel is
    /// `kernel`.
    fn run(
        &self,
        kernel: &str,
        runs: &str,
        slot: &str,
        size: i64,
    ) -> Result<(Vec<u8>, String), String> {
        self.run_built(kernel, runs, slot, size, None)
    }

    /// As `run`, in a build made as `build` says (none: clean).
    fn run_built(
        &self,
        kernel: &str,
        runs: &str,
        slot: &str,
        size: i64,
        build: Option<&str>,
    ) -> Result<(Vec<u8>, String), String> {
        self.run_with(kernel, runs, slot, size, build, None)
    }

    /// As `run_built`, optionally supplying `extra_files` on the boot image.
    fn run_with(
        &self,
        kernel: &str,
        runs: &str,
        slot: &str,
        size: i64,
        build: Option<&str>,
        extra_files: Option<&Tree>,
    ) -> Result<(Vec<u8>, String), String> {
        let build = build.map(str::to_string);
        let (image, report, _) = generate_image(
            &self.store,
            BWRAP,
            self.root(),
            self.tree("tool", &[("bin/img", TOOL, 0o755)]),
            "bin/img",
            self.tree("source", &[("socs/soc", "rk", 0o644)]),
            self.tree("description", &[("board", "zero", 0o644)]),
            "board",
            self.tree(
                &format!("payload-{kernel}"),
                &[("kernel", kernel, 0o644), ("cmdline", "quiet", 0o644)],
            ),
            runs,
            slot,
            size,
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
            None,
            None,
            FanIn::values(&[]),
            None,
            build.as_ref(),
            None,
            extra_files,
            &Ctx::new(),
        )
        .map_err(|e| e.to_string())?;
        let store = Store::open(&self.store).expect("store");
        let read = |object: &gaia_types::StoreRef| {
            std::fs::read(object.path_in(&store).expect("in the store")).expect("read")
        };
        Ok((
            read(&image.object),
            String::from_utf8(read(&report.object)).expect("text"),
        ))
    }

    fn made(&self) -> usize {
        let store = Store::open(&self.store).expect("store");
        step_records(&logs_dir(&store))
            .into_iter()
            .filter(|r| r.step == "gaia.generate.image" && r.made)
            .count()
    }
}

const RUNS: &str = r#"{
  "fit": ["fit", "@description@", "@payload@"],
  "args": ["write", "@description@", "@payload@", "@slot@", "@size@", "@out@"],
  "verify": ["verify", "@out@", "board"]
}"#;

#[test]
fn the_tool_writes_the_image_from_the_payload_and_says_what_fits() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let (image, report) = f.run("k1", RUNS, "base", 4096).expect("made");
    assert_eq!(image.len(), 4096);
    assert!(image.starts_with(b"board zero slot base kernel k1\n"));
    assert!(image[40..].iter().all(|b| *b == 0));
    // What the fit run printed: each payload file and its stored size.
    // Every run's standard output, in the order of the runs.
    assert_eq!(
        report,
        "cmdline 5\nkernel 2\nwrote slot base\nread back ok\n"
    );
    // The same again is found; another payload, slot or size is made.
    f.run("k1", RUNS, "base", 4096).expect("again");
    assert_eq!(f.made(), 1);
    f.run("k2", RUNS, "base", 4096).expect("another payload");
    f.run("k1", RUNS, "trial", 4096).expect("another slot");
    let (bigger, _) = f.run("k1", RUNS, "base", 8192).expect("another size");
    assert_eq!(bigger.len(), 8192);
    assert_eq!(f.made(), 4);
}

/// A run that names `@build@` is given how the build was made, and the step
/// is keyed on it; a run that does not name it shares the clean build's
/// step.
#[test]
fn an_image_run_is_given_the_build_by_name() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let built = RUNS.replace("\"@slot@\", \"@size@\"", "\"@build@\", \"@size@\"");
    assert_ne!(built, RUNS);
    let (clean, _) = f.run("k", &built, "", 4096).expect("clean");
    let (dev, _) = f
        .run_built("k", &built, "", 4096, Some("dev-reuse"))
        .expect("dev");
    assert_ne!(clean, dev, "the tool wrote what it was told");
    assert!(String::from_utf8_lossy(&dev).contains("dev-reuse"));
    assert_eq!(f.made(), 2);
    f.run("k", RUNS, "s", 4096).expect("clean");
    let before = f.made();
    f.run_built("k", RUNS, "s", 4096, Some("dev-reuse"))
        .expect("dev");
    assert_eq!(f.made(), before, "not told, the same step");
}

#[test]
fn a_payload_that_does_not_fit_a_wrong_size_and_a_failed_verify_fail() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    // The fit run fails before the image is written.
    let why = f
        .run("a-kernel-over-sixteen-bytes", RUNS, "base", 4096)
        .expect_err("over its bay");
    println!("{why}");
    assert!(why.contains("gaia.generate.image: exited 3"), "{why}");
    // The tool wrote another size than the image's.
    let short = RUNS.replace("\"@out@\"]", "\"@out@\", \"short\"]");
    let why = f.run("k1", &short, "base", 4096).expect_err("ten bytes");
    assert!(
        why.contains("bin/img wrote 10 bytes at @out@; the image's size is 4096"),
        "{why}"
    );
    // What it wrote does not verify.
    let other = RUNS.replace(
        "\"verify\", \"@out@\", \"board\"",
        "\"verify\", \"@out@\", \"other\"",
    );
    let why = f.run("k1", &other, "base", 4096).expect_err("verify");
    assert!(why.contains("gaia.generate.image: exited 1"), "{why}");
}

#[test]
fn what_cannot_be_run_is_refused_before_anything_runs() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    for (runs, slot, size, message) in [
        (
            RUNS.replace("@payload@", "@payloads@"),
            "base",
            4096,
            "names @payloads@; the names are @source@, @description@, @payload@, @slot@, @size@, @out@, @rootfs@, @verity-table@, @product@, @version@",
        ),
        (
            RUNS.to_string(),
            "",
            4096,
            "names @slot@, and the image has no slot id",
        ),
        (
            RUNS.to_string(),
            "base",
            0,
            "names @size@, and the recipe gives no size",
        ),
        (
            RUNS.replace("\"@size@\", \"@out@\"", "\"@size@\""),
            "base",
            4096,
            "no argument of `args` names @out@",
        ),
        (
            r#"{"fit": [], "args": [], "extra": 1}"#.to_string(),
            "base",
            4096,
            "the runs are not `fit`, `args` and `verify` lists",
        ),
    ] {
        let why = f.run("k1", &runs, slot, size).expect_err(message);
        assert!(why.contains(message), "{why}");
    }
    assert_eq!(f.made(), 0);
    assert_eq!(
        unknown_image_tokens("@payload@/x @out@"),
        Vec::<String>::new()
    );
    assert_eq!(
        unknown_image_tokens("@payloads@ user@host a@b.c"),
        ["@payloads@"]
    );
}

const BUNDLE: &str = r#"{
  "args": ["bundle", "@out@", "@payload@", "@rootfs@", "@verity-table@", "@product@", "@version@", "--payload-out", "@payload-out@"],
  "signature": "lemnos-slot-bundle",
  "verify": ["checkbundle", "@out@"],
  "verify_key_args": ["--pubkey", "@pubkey@"]
}"#;

/// The bundle run writing a real slot bundle, unsigned (Lemnos's, from
/// `tests/data/lemnos-slot-bundle`), which Gaia signs.
const SIGNED: &str = r#"{
  "args": ["bundle", "@out@", "@payload@", "@rootfs@", "@verity-table@", "@product@", "@version@", "--from", "@source@/unsigned.bundle"],
  "signature": "lemnos-slot-bundle",
  "verify": ["checksigned", "@out@"],
  "verify_key_args": ["--pubkey", "@pubkey@"]
}"#;

/// Lemnos's documented test seed, `[7; 32]`, and its key id.
const SEED7_ID: &str = "fe812c12f3ab4ce6ac5db69ac352f906cb1b11ef43fb33e252ef7ff552263889";

/// A file of `tests/data/lemnos-slot-bundle`, unpacked.
fn golden(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/lemnos-slot-bundle")
        .join(format!("{name}.xz"));
    let out = std::process::Command::new("xz")
        .args(["-dc"])
        .arg(&path)
        .output()
        .expect("xz");
    assert!(out.status.success(), "xz -dc {}", path.display());
    out.stdout
}

impl Fixture {
    /// A file as the slot's root image and one as its verity table, and
    /// the bundle run on them; `key` is the environment variable that
    /// names a key file, and what the build says identifies the key.
    fn bundle(&self, runs: &str, key: Option<(&str, &str)>) -> Result<String, String> {
        let (image, _, as_bundled) = self.bundle_all(runs, key)?;
        Ok(format!(
            "{}{}",
            String::from_utf8(image).expect("text"),
            if as_bundled.is_empty() {
                String::new()
            } else {
                format!("payload-out cmdline {as_bundled}")
            }
        ))
    }

    /// The bundle's bytes and the step's report.
    fn bundle_bytes(
        &self,
        runs: &str,
        key: Option<(&str, &str)>,
    ) -> Result<(Vec<u8>, String), String> {
        self.bundle_all(runs, key)
            .map(|(image, report, _)| (image, report))
    }

    /// The bundle's bytes, the report and the payload's cmdline as the
    /// tool bundled it.
    fn bundle_all(
        &self,
        runs: &str,
        key: Option<(&str, &str)>,
    ) -> Result<(Vec<u8>, String, String), String> {
        let store = Store::open(&self.store).expect("store");
        let file = |name: &str, bytes: &[u8]| {
            let path = self.root.join(name);
            std::fs::write(&path, bytes).expect("write");
            store.put_file(&path).expect("put")
        };
        let rootfs = gaia_types::Image {
            kind: gaia_types::ImageKind::Filesystem,
            object: file("rootfs.img", &[9u8; 4096]).into(),
            size: gaia_types::Size(4096),
            partitions: Vec::new(),
        };
        let table = gaia_types::Artifact {
            kind: gaia_types::ArtifactKind::parse("verity-table"),
            object: file("table", b"root_hash abc").into(),
        };
        let (env, id) = match key {
            Some((env, id)) => (Some(env.to_string()), Some(id.to_string())),
            None => (None, None),
        };
        // The public half is beside the key, under a second variable.
        let pubkey = key.map(|_| "GAIA_TEST_BUNDLE_PUBKEY".to_string());
        let (image, report, payload) = generate_image(
            &self.store,
            BWRAP,
            self.root(),
            self.tree("tool", &[("bin/img", TOOL, 0o755)]),
            "bin/img",
            self.tree("source", &[("socs/soc", "rk", 0o644)]),
            self.tree("description", &[("board", "zero", 0o644)]),
            "board",
            self.tree(
                "payload-b",
                &[("kernel", "k1", 0o644), ("cmdline", "quiet", 0o644)],
            ),
            runs,
            "base",
            0,
            Some(&rootfs),
            Some(&table),
            env.as_ref(),
            id.as_ref(),
            pubkey.as_ref(),
            Some(&"helios".to_string()),
            Some(&"2026.2.0".to_string()),
            None,
            None,
            None,
            None,
            None,
            FanIn::values(&[]),
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .map_err(|e| e.to_string())?;
        // The payload as the tool bundled it, when a run asked for it.
        let written = payload.object.path_in(&store).expect("in the store");
        let as_bundled = std::fs::read_to_string(written.join("cmdline")).unwrap_or_default();
        Ok((
            std::fs::read(image.object.path_in(&store).expect("in the store")).expect("read"),
            std::fs::read_to_string(report.object.path_in(&store).expect("in the store"))
                .expect("report"),
            as_bundled,
        ))
    }
}

/// A file that holds the whole slot: the tool is given the root image, its
/// verity table and the image's product and version beside the payload, and
/// a signing key only when the build has one.
#[test]
fn a_bundle_is_written_from_the_slot_and_signed_when_there_is_a_key() {
    if !available() {
        return;
    }
    // The key is a file the environment names: the test runs again in a
    // process of its own that has the variable.
    if std::env::var_os("GAIA_TEST_BUNDLE_KEY").is_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let status = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args([
                "a_bundle_is_written_from_the_slot_and_signed_when_there_is_a_key",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("GAIA_TEST_BUNDLE_KEY", dir.path().join("dev.key"))
            .env("GAIA_TEST_BUNDLE_PUBKEY", dir.path().join("dev.pub"))
            .status()
            .expect("child");
        assert!(status.success(), "the test failed in its child");
        return;
    }
    let f = Fixture::new();
    let unsigned = f.bundle(BUNDLE, None).expect("unsigned");
    assert_eq!(
        unsigned,
        "product helios version 2026.2.0\nkernel k1\nrootfs 4096 bytes\ntable root_hash abc\nunsigned\npayload-out cmdline quiet roothash=abc\n",
        "the bundle, and the payload as the tool bundled it (the step's third output)"
    );
    // The tool writes the bundle unsigned, Gaia signs it here: the bytes
    // are the ones the tool wrote holding the key itself (Lemnos's
    // lemnos-ctl at f84a02fc, both written from the same slot).
    let key = std::path::PathBuf::from(
        std::env::var_os("GAIA_TEST_BUNDLE_KEY").expect("set for the child"),
    );
    std::fs::write(&key, [7u8; 32]).expect("write");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    std::fs::write(
        std::env::var_os("GAIA_TEST_BUNDLE_PUBKEY").expect("set for the child"),
        "the public half",
    )
    .expect("write");
    std::fs::create_dir_all(f.root.join("source")).expect("mkdir");
    std::fs::write(
        f.root.join("source/unsigned.bundle"),
        golden("unsigned.bundle"),
    )
    .expect("write");
    let (signed, report) = f
        .bundle_bytes(SIGNED, Some(("GAIA_TEST_BUNDLE_KEY", SEED7_ID)))
        .expect("signed");
    assert!(
        signed == golden("signed.bundle"),
        "Gaia's signed bundle is not the one lemnos-ctl signs with the same key"
    );
    assert_eq!(
        hex(&<sha2::Sha256 as sha2::Digest>::digest(&signed)),
        "a81e61c5eb1fcb2a7335ab1d47b11c7666b3e78f4c7d9f3077efe8e93039ae0a"
    );
    assert!(report.contains("key in sandbox: no\n"), "{report}");
    assert!(
        report.contains(&format!(
            "signed by Gaia with key id {SEED7_ID}: 1261056 bytes"
        )),
        "{report}"
    );
    assert!(
        report.contains("signature there\n"),
        "the verify run checked it: {report}"
    );
    let made = f.made();
    // The same key again: found, and the key is not read.
    f.bundle_bytes(SIGNED, Some(("GAIA_TEST_BUNDLE_KEY", SEED7_ID)))
        .expect("again");
    assert_eq!(f.made(), made);

    // The key never reaches the sandbox: no bind of it, nor its path, in
    // any command line the step ran, and no byte of it in a log.
    let store = Store::open(&f.store).expect("store");
    let logs = logs_dir(&store);
    let mut texts = String::new();
    for entry in std::fs::read_dir(logs.join("gaia.generate.image"))
        .expect("logs")
        .flatten()
    {
        texts.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
    }
    assert!(!texts.contains("/signing-key"), "a key bound in a sandbox");
    assert!(
        !texts.contains(&key.display().to_string()),
        "the key file's path is in a sandbox's command line"
    );
    assert!(
        !texts.contains(&"07".repeat(32)),
        "the key's bytes are in a log"
    );

    // Another key than the build names: refused on this machine, naming
    // both ids, after the tool ran and before anything is stored.
    std::fs::write(&key, [8u8; 32]).expect("write");
    let why = f
        .bundle_bytes(
            SIGNED,
            Some(("GAIA_TEST_BUNDLE_KEY", "00".repeat(32).as_str())),
        )
        .expect_err("not the key the build names");
    assert!(
        why.contains("the key file GAIA_TEST_BUNDLE_KEY names has key id ")
            && why.contains(&format!("the build is keyed on {}", "00".repeat(32))),
        "{why}"
    );
    // A key others can read is refused.
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let why = f
        .bundle_bytes(
            SIGNED,
            Some(("GAIA_TEST_BUNDLE_KEY", "11".repeat(32).as_str())),
        )
        .expect_err("a loose key");
    assert!(why.contains("is mode 0644"), "{why}");
    // The key's bytes as hex, whole: a short run such as "0808" can be in a
    // log path's timestamp (seen: `1796080822117189385-….log`).
    assert!(
        !why.contains(&"08".repeat(32)),
        "no key bytes in an error: {why}"
    );

    // What is refused: a key with nothing that says which, a variable that
    // names no file, runs that name no signature, runs that would give the
    // tool the key, and a name the recipe gives nothing for.
    let why = f
        .bundle(BUNDLE, Some(("GAIA_TEST_BUNDLE_KEY", "")))
        .expect_err("no identity");
    assert!(why.contains("nothing says which key it is"), "{why}");
    let why = f
        .bundle(BUNDLE, Some(("GAIA_TEST_NO_SUCH_KEY", "any")))
        .expect_err("no file");
    assert!(
        why.contains("GAIA_TEST_NO_SUCH_KEY is not set to a key file's path"),
        "{why}"
    );
    let no_signature = BUNDLE.replace("\"signature\": \"lemnos-slot-bundle\",", "");
    let why = f
        .bundle(&no_signature, Some(("GAIA_TEST_BUNDLE_KEY", "any")))
        .expect_err("no signature");
    assert!(
        why.contains("name no `signature` for Gaia to make"),
        "{why}"
    );
    let key_args = BUNDLE.replace(
        "\"signature\": \"lemnos-slot-bundle\",",
        "\"key_args\": [\"--key\", \"@key@\"],",
    );
    let why = f
        .bundle(&key_args, Some(("GAIA_TEST_BUNDLE_KEY", "any")))
        .expect_err("key_args");
    assert!(why.contains("unknown field `key_args`"), "{why}");
    let names_key = BUNDLE.replace(
        "\"@payload-out@\"]",
        "\"@payload-out@\", \"--key\", \"@key@\"]",
    );
    let why = f.bundle(&names_key, None).expect_err("@key@");
    assert!(why.contains("names @key@"), "{why}");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

const INSTALL: &str = r#"{
  "args": ["install", "@bundle@", "@slot@", "@out@"],
  "verify": ["checkinstall", "@out@", "@slot@"]
}"#;

impl Fixture {
    /// The directory the install run writes from a bundle of `bytes`.
    fn install(
        &self,
        runs: &str,
        bytes: Option<&[u8]>,
        size: i64,
    ) -> Result<(PathBuf, String), String> {
        let store = Store::open(&self.store).expect("store");
        let bundle = bytes.map(|bytes| {
            let path = self.root.join("the.bundle");
            std::fs::write(&path, bytes).expect("write");
            gaia_types::Artifact {
                kind: gaia_types::ArtifactKind::parse("generated-image"),
                object: store.put_file(&path).expect("put").into(),
            }
        });
        let (tree, report, _) = generate_tree(
            &self.store,
            BWRAP,
            self.root(),
            self.tree("tool", &[("bin/img", TOOL, 0o755)]),
            "bin/img",
            self.tree("source", &[("socs/soc", "rk", 0o644)]),
            self.tree("description", &[("board", "zero", 0o644)]),
            "board",
            self.tree("payload-i", &[("kernel", "k1", 0o644)]),
            runs,
            "base",
            size,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            bundle.as_ref(),
            None,
            None,
            None,
            None,
            FanIn::values(&[]),
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .map_err(|e| e.to_string())?;
        Ok((
            tree.object.path_in(&store).expect("in the store"),
            String::from_utf8(
                std::fs::read(report.object.path_in(&store).expect("in the store")).expect("read"),
            )
            .expect("text"),
        ))
    }
}

/// A directory the tool fills from the slot's bundle: a data partition's
/// contents with the slot installed, in the tool's own layout.
#[test]
fn a_directory_is_written_from_the_bundle() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let (dir, report) = f
        .install(INSTALL, Some(b"product helios\n"), 0)
        .expect("made");
    assert_eq!(
        std::fs::read_to_string(dir.join("slots/base.bundle")).expect("installed"),
        "product helios\n"
    );
    assert_eq!(report, "installed base\ninstall ok\n");
    // The same bundle again is found; another is made.
    f.install(INSTALL, Some(b"product helios\n"), 0)
        .expect("again");
    f.install(INSTALL, Some(b"product other\n"), 0)
        .expect("another bundle");
    let store = Store::open(&f.store).expect("store");
    let made = step_records(&logs_dir(&store))
        .into_iter()
        .filter(|r| r.step == "gaia.generate.tree" && r.made)
        .count();
    assert_eq!(made, 2);

    // No bundle given, a size, and no directory written: each refused.
    let why = f.install(INSTALL, None, 0).expect_err("no bundle");
    assert!(
        why.contains("names @bundle@, and the recipe gives no bundle"),
        "{why}"
    );
    let why = f
        .install(INSTALL, Some(b"product helios\n"), 4096)
        .expect_err("a size");
    assert!(why.contains("a directory has no size"), "{why}");
    let none = INSTALL.replace("\"@out@\"]", "\"@out@\", \"none\"]");
    let why = f
        .install(&none, Some(b"product helios\n"), 0)
        .expect_err("nothing written");
    assert!(
        why.contains("gaia.generate.tree: bin/img wrote no directory at @out@"),
        "{why}"
    );
}

const DATA: &str = r#"{
  "args": ["datapart", "@bundle@", "@boot-image@", "@keys@", "@time@", "@data-size@", "@out@", "@firmware@"],
  "verify": ["checkdata", "@out@", "@boot-image@"]
}"#;

impl Fixture {
    /// The directory the data run writes, given a boot image, a keys file
    /// and a partition size, each when `Some`.
    fn data(
        &self,
        boot: Option<&[u8]>,
        keys: Option<&str>,
        data_size: Option<i64>,
        firmware: bool,
    ) -> Result<(PathBuf, String), String> {
        let store = Store::open(&self.store).expect("store");
        let artifact = |name: &str, bytes: &[u8]| {
            let path = self.root.join(name);
            std::fs::write(&path, bytes).expect("write");
            gaia_types::Artifact {
                kind: gaia_types::ArtifactKind::parse("generated-image"),
                object: store.put_file(&path).expect("put").into(),
            }
        };
        let bundle = artifact("the.bundle", b"product helios\n");
        let boot = boot.map(|bytes| artifact("boot.img", bytes));
        let keys = keys.map(|text| self.tree("keys", &[("keys", text, 0o644)]));
        let firmware = firmware.then(|| gaia_types::Artifact {
            kind: gaia_types::ArtifactKind::DeviceTree,
            object: self
                .tree(
                    "firmware",
                    &[
                        ("board.dtb", "dtb", 0o644),
                        ("ramoops-pi5.dtbo", "o", 0o644),
                    ],
                )
                .object,
        });
        let (tree, report, _) = generate_tree(
            &self.store,
            BWRAP,
            self.root(),
            self.tree("tool", &[("bin/img", TOOL, 0o755)]),
            "bin/img",
            self.tree("source", &[("socs/soc", "rk", 0o644)]),
            self.tree("description", &[("board", "zero", 0o644)]),
            "board",
            self.tree("payload-i", &[("kernel", "k1", 0o644)]),
            DATA,
            "base",
            0,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&bundle),
            boot.as_ref(),
            keys.as_ref(),
            data_size.as_ref(),
            firmware.as_ref(),
            FanIn::values(&[]),
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .map_err(|e| e.to_string())?;
        Ok((
            tree.object.path_in(&store).expect("in the store"),
            String::from_utf8(
                std::fs::read(report.object.path_in(&store).expect("in the store")).expect("read"),
            )
            .expect("text"),
        ))
    }
}

/// A data run is given the boot image, the component's keys, the build's
/// source date and the partition's size; each named and not given is
/// refused.
#[test]
fn a_data_run_is_given_the_boot_image_keys_time_and_size() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let (dir, report) = f
        .data(Some(b"BOOT"), Some("abcd bench\n"), Some(1 << 30), true)
        .expect("made");
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).expect(name);
    assert_eq!(read("bundle"), "product helios\n");
    assert_eq!(read("boot"), "BOOT");
    assert_eq!(read("keys"), "abcd bench\n");
    assert_eq!(read("stamp"), "1970-01-01T00:00:00Z 1073741824\n");
    assert_eq!(read("firmware"), "board.dtb\nramoops-pi5.dtbo\n");
    assert_eq!(report, "data for 1073741824 bytes\ndata ok\n");
    // Another size, other keys, another boot image: each another step.
    f.data(Some(b"BOOT"), Some("abcd bench\n"), Some(1 << 29), true)
        .expect("another size");
    f.data(Some(b"BOOT"), Some("ef01 other\n"), Some(1 << 30), true)
        .expect("other keys");
    f.data(Some(b"BOOT2"), Some("abcd bench\n"), Some(1 << 30), true)
        .expect("another boot image");
    let store = Store::open(&f.store).expect("store");
    let made = step_records(&logs_dir(&store))
        .into_iter()
        .filter(|r| r.step == "gaia.generate.tree" && r.made)
        .count();
    assert_eq!(made, 4);

    let error = f
        .data(Some(b"B"), Some("k\n"), Some(1), false)
        .expect_err("no firmware");
    assert!(
        error.contains("names @firmware@, and the recipe gives no device trees"),
        "{error}"
    );
    for (boot, keys, size, why) in [
        (
            None,
            Some("k\n"),
            Some(1),
            "names @boot-image@, and the recipe gives no boot image",
        ),
        (
            Some(&b"B"[..]),
            None,
            Some(1),
            "names @keys@, and the component gives no keys file",
        ),
        (
            Some(&b"B"[..]),
            Some("k\n"),
            None,
            "names @data-size@, and the build gives no partition size",
        ),
    ] {
        let error = f.data(boot, keys, size, true).expect_err("refused");
        assert!(error.contains(why), "{error}");
    }
}

const TOOLED: &str = r#"{
  "args": ["runtool", "@tool:helper@", "@out@"],
  "tools": {"helper": "bin/helper"}
}"#;

impl Fixture {
    /// The directory a run naming `@tool:helper@` writes, given `tools`.
    fn tooled(&self, runs: &str, names: &str, tools: &[Tree]) -> Result<PathBuf, String> {
        let store = Store::open(&self.store).expect("store");
        let tools: Vec<Option<Tree>> = tools.iter().cloned().map(Some).collect();
        let (tree, _, _) = generate_tree(
            &self.store,
            BWRAP,
            self.root(),
            self.tree("tool", &[("bin/img", TOOL, 0o755)]),
            "bin/img",
            self.tree("source", &[("socs/soc", "rk", 0o644)]),
            self.tree("description", &[("board", "zero", 0o644)]),
            "board",
            self.tree("payload-i", &[("kernel", "k1", 0o644)]),
            runs,
            "base",
            0,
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
            None,
            None,
            FanIn::values(&tools),
            Some(&names.to_string()),
            None,
            None,
            None,
            &Ctx::new(),
        )
        .map_err(|e| e.to_string())?;
        Ok(tree.object.path_in(&store).expect("in the store"))
    }
}

/// A run names another component's program as `@tool:NAME@`: its build is
/// bound read-only and the word is the program's path there. A name not
/// given, a build without the program and a build the runs do not map are
/// refused.
#[test]
fn a_run_calls_another_components_program_by_name() {
    if !available() {
        return;
    }
    let f = Fixture::new();
    let helper = |said: &str| {
        f.tree(
            &format!("helper-{said}"),
            &[("bin/helper", &format!("#!/bin/sh\necho {said}\n"), 0o755)],
        )
    };
    let out = f.tooled(TOOLED, "helper", &[helper("one")]).expect("made");
    assert_eq!(
        std::fs::read_to_string(out.join("said")).expect("said"),
        "one\n"
    );
    // Another build of the program is another step.
    let out = f.tooled(TOOLED, "helper", &[helper("two")]).expect("made");
    assert_eq!(
        std::fs::read_to_string(out.join("said")).expect("said"),
        "two\n"
    );
    for (names, tools, why) in [
        (
            "",
            vec![],
            "names @tool:helper@, and the recipe gives no build of it",
        ),
        (
            "helper",
            vec![f.tree("empty", &[("bin/other", "x", 0o755)])],
            "the build of tool helper has no bin/helper",
        ),
        (
            "helper other",
            vec![helper("one"), helper("one")],
            "a build of tool other is given, and the runs map no `other`",
        ),
        (
            "helper",
            vec![],
            "0 tool builds are given and 1 names for them",
        ),
    ] {
        let error = f.tooled(TOOLED, names, &tools).expect_err(why);
        assert!(error.contains(why), "{error}");
    }
}

const RUNS_EXTRA_ARGS: &str = r#"{
  "fit": ["fit-extra", "@description@", "@payload@", "@extra-file-args@"],
  "args": ["write-extra", "@description@", "@payload@", "@slot@", "@size@", "@out@", "@extra-file-args@"],
  "verify": ["verify-extra", "@out@", "board", "@extra-file-args@"],
  "extra_file_args": ["--extra-file", "@extra-src@:@extra-dest@"]
}"#;

const RUNS_EXTRA_DIR: &str = r#"{
  "args": ["write-dir", "@out@", "@extra-files@", "@size@"]
}"#;

/// Extra boot files are bound read-only at `/extra-files`, expanded in sorted
/// relative-path order wherever `@extra-file-args@` appears, keyed by digest,
/// and refused if supplied to runs that name neither `@extra-file-args@` nor
/// `@extra-files@`.
#[test]
fn extra_boot_files_expand_sorted_key_by_digest_and_fail_closed() {
    if !available() {
        return;
    }
    let f = Fixture::new();

    // Without extra_files, `@extra-file-args@` expands to zero arguments.
    let (plain, report) = f
        .run_with("k1", RUNS_EXTRA_ARGS, "base", 4096, None, None)
        .expect("without extra files");
    assert!(plain.starts_with(b"board zero slot base kernel k1\n\0"));
    assert_eq!(
        report,
        "cmdline 5\nkernel 2\nwrote slot base\nread back ok\n"
    );
    assert_eq!(f.made(), 1);

    // With extra_files, each file is passed in sorted relative-path order across
    // fit, args, and verify.
    let extra_v1 = f.tree(
        "extra-v1",
        &[
            ("z-update.bin", "v1-bin", 0o644),
            ("a-update.sig", "v1-sig", 0o644),
            ("sub/flag.txt", "on", 0o644),
        ],
    );
    let (with_v1, report_v1) = f
        .run_with("k1", RUNS_EXTRA_ARGS, "base", 4096, None, Some(&extra_v1))
        .expect("with extra files");
    let header_v1 = String::from_utf8_lossy(
        with_v1
            .split(|b| *b == 0)
            .next()
            .expect("header before padding"),
    );
    assert_eq!(
        header_v1,
        "board zero slot base kernel k1\n\
         extra a-update.sig=v1-sig\n\
         extra sub/flag.txt=on\n\
         extra z-update.bin=v1-bin\n"
    );
    assert_eq!(
        report_v1,
        "cmdline 5\n\
         kernel 2\n\
         extra a-update.sig 6\n\
         extra sub/flag.txt 2\n\
         extra z-update.bin 6\n\
         wrote slot base\n\
         verified extra a-update.sig\n\
         verified extra sub/flag.txt\n\
         verified extra z-update.bin\n\
         read back ok\n"
    );
    assert_eq!(f.made(), 2);

    // Same extra files hit the cache.
    f.run_with("k1", RUNS_EXTRA_ARGS, "base", 4096, None, Some(&extra_v1))
        .expect("cached");
    assert_eq!(f.made(), 2);

    // Changing one extra file's contents changes the step key and rebuilds.
    let extra_v2 = f.tree(
        "extra-v2",
        &[
            ("z-update.bin", "v2-bin", 0o644),
            ("a-update.sig", "v1-sig", 0o644),
            ("sub/flag.txt", "on", 0o644),
        ],
    );
    let (with_v2, _) = f
        .run_with("k1", RUNS_EXTRA_ARGS, "base", 4096, None, Some(&extra_v2))
        .expect("rebuilt");
    assert_ne!(with_v1, with_v2);
    assert!(String::from_utf8_lossy(&with_v2).contains("extra z-update.bin=v2-bin\n"));
    assert_eq!(f.made(), 3);

    // `@extra-files@` passes the directory directly, and fails if no extra files are given.
    let extra_dir = f.tree(
        "extra-dir",
        &[("a.bin", "one", 0o644), ("b.sig", "two", 0o644)],
    );
    let (dir_img, dir_report) = f
        .run_with("k1", RUNS_EXTRA_DIR, "base", 4096, None, Some(&extra_dir))
        .expect("extra dir");
    assert_eq!(dir_report, "wrote dir\n");
    assert!(String::from_utf8_lossy(&dir_img).starts_with("dir\na.bin=one\nb.sig=two\n"));
    let why = f
        .run_with("k1", RUNS_EXTRA_DIR, "base", 4096, None, None)
        .expect_err("no extra files for @extra-files@");
    assert!(
        why.contains("names @extra-files@, and the image gives no extra boot files"),
        "{why}"
    );

    // Fail closed when extra files are given to runs that never handle them.
    let why = f
        .run_with("k1", RUNS, "base", 4096, None, Some(&extra_v1))
        .expect_err("unhandled extra files");
    assert!(
        why.contains("no run names `@extra-file-args@` or `@extra-files@`"),
        "{why}"
    );
}
