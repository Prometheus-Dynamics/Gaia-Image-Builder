//! Gaia's own changes to the Buildroot source it builds with.
//!
//! Seven patches ship in `patches/`, as `git format-patch` writes them for
//! Buildroot (`-p1`). They are applied to a copy of the source before any
//! Buildroot step uses it, so every make (the host stage, its plan, the OS
//! build) runs the same patched tree:
//!
//! - **0001**: per-package trees are cloned with `cp --reflink=auto`
//!   instead of one `rsync`, so assembling `target/` and `host/` makes
//!   copy-on-write clones on a filesystem with reflinks.
//! - **0002**: two `$(shell)` calls made while the Makefiles are read become
//!   `:=` and `firstword`/`patsubst`, with the same values.
//! - **0003**: Buildroot's bison and flex choice
//!   (`support/dependencies/check-host-bison-flex.mk`) takes the machine's
//!   programs when they are at least Buildroot's own versions, not any
//!   program on the PATH. The dtc host build uses that choice.
//! - **0004**: the kernel's dtc parser (`linux/linux.mk`) uses the same
//!   choice, instead of always building host-bison and host-flex.
//! - **0005**: Rust 1.99.0 (`package/rust`, `package/rust-bin`, by
//!   Buildroot's `utils/update-rust`): its LLVM, 23.1, is the pinned
//!   LLVM's.
//! - **0006**: the kernel built with LLVM and Rust: `host-llvm-prebuilt`
//!   (LLVM 23.1.5's own release build: clang, lld, the binary tools,
//!   libclang), rust-src with `host-rust-bin`, bindgen 0.73.2 on that
//!   libclang, and `BR2_LINUX_KERNEL_LLVM` (`LLVM=1`, `RUSTC`, `BINDGEN`,
//!   `RUST_LIB_SRC`, the tools there before the kernel's configuration).
//!   A board's `[kernel] toolchain = "llvm"` asks for it.
//! - **0007**: Buildroot's m4 choice (`support/dependencies/check-host-m4.mk`,
//!   new): host-autoconf and host-libtool take the machine's m4 when it is
//!   GNU M4 1.4 at Buildroot's own patch release (1.4.21) or a later one,
//!   and host-m4 is built otherwise.
//!
//! Each patch is applied to the exact upstream text, strictly (`patch -p1
//! --fuzz=0`). 0003 to 0007 change what a build makes (`changes_outputs`).
//!
//! Each patch names the Buildroot versions it is made for (`versions`), and
//! the version of a source is the `BR2_VERSION` its `Makefile` exports. For
//! a source:
//!
//! - a patch made for its version is applied, and one that does not apply
//!   fails the step, naming the patch and the version: nothing listed is
//!   left out of a build quietly;
//! - a patch not made for its version is not listed for it, and is neither
//!   applied nor named; a build that sets an option such a patch adds
//!   (`options`: 0006's `BR2_LINUX_KERNEL_LLVM`, from a board's
//!   `[kernel] toolchain = "llvm"`) fails before Buildroot runs, naming the
//!   option, the patch and the versions it is made for;
//! - a version no patch is made for fails: a new Buildroot pin is checked
//!   against each patch and added to its `versions` first.
//!
//! The keys: the package-level keys (the host stage's and the plan's, and
//! the OS build's) hash the unpatched source's digest. A patch that changes
//! no output adds nothing to the key when it applies, so the two speed
//! patches add nothing to any key. The off switch adds an entry, because the
//! build then differs from the default one. A patch that changes outputs
//! (`changes_outputs`) adds its digest when it applies.
//!
//! `GAIA_BUILDROOT_PATCHES=off` builds the source as it is, and only a
//! stand-in Buildroot (a test's, with no `BR2_VERSION`): a real Buildroot
//! source with it fails the step, so no build drops Gaia's patches quietly.

use gaia_step::{Ctx, Digest, KeyBuilder, Step, StepError, Store, Tool, Work};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const NAME: &str = "gaia.os.buildroot.patch";
/// The work directory this step expects when no earlier run recorded its
/// size. In RAM when there is room (see `gaia_step::Step::ram_work`): a tree
/// of many small files is written once to the store's disk, not written,
/// read back and renamed there.
const WORK_BYTES: u64 = 1 << 30;
/// Changes when how the patches are applied changes.
/// 2: the copy keeps file modes (1 lost them, and Buildroot's scripts with them).
/// 3: only the patches made for the source's version are listed, and one of
/// them that does not apply fails (2 skipped it).
const RECIPE_VERSION: u32 = 3;
/// The environment variable that turns the patches off (`off`) or on.
pub(crate) const ENV: &str = "GAIA_BUILDROOT_PATCHES";
/// The key entry the choice adds, when it is not the default.
pub(crate) const KEY_NAME: &str = "gaia.buildroot-patches";
/// The step's report: one line per patch applied, `applied <name>`.
const REPORT: &str = "patches.txt";

/// One patch of Buildroot's source, as the text `patch` reads.
pub(crate) struct GaiaPatch {
    pub name: &'static str,
    pub text: &'static str,
    /// Whether the patch changes what Buildroot makes (not only how fast):
    /// when it applies, its digest is in the key of every build.
    pub changes_outputs: bool,
    /// The Buildroot versions (`BR2_VERSION`) the patch is made for: each
    /// checked to apply, by the fixtures' tests.
    pub versions: &'static [&'static str],
    /// The Buildroot options the patch adds: a build that sets one needs it.
    pub options: &'static [&'static str],
}

/// Both Buildroot versions Gaia pins.
const BOTH: &[&str] = &["2026.02.3", "2026.08"];

/// The patches, in the order they are applied.
///
/// 0003 and 0004 change what a build makes (`changes_outputs`): they choose
/// the machine's bison and flex or Buildroot's host-bison and host-flex, so
/// the built host tools differ. Once one applies, its digest is in the key of
/// every Buildroot build, so a store entry made without it is never reused
/// with it (and the other way round). That also re-keys builds that have no
/// dtc or kernel dtc parser, once: a coarse key, kept because the entry is
/// the same for all of them. The host plan's values list
/// `BR2_BISON_HOST_DEPENDENCY` and `HOST_DTC_DEPENDENCIES`, so a machine with
/// other tools keys a different host stage.
///
/// The minimum: bison 3.8.2 and flex 2.6.4, the versions Buildroot builds as
/// its own host tools (`BR2_BISON_HOST_MIN_VERSION`, `BR2_FLEX_HOST_MIN_VERSION`
/// in `support/dependencies/check-host-bison-flex.mk`). The dtc 1.7.2 tarball
/// states no minimum: its parser and lexer are generated at build time
/// (`dtc-parser.y` uses `%locations`, `dtc-lexer.l` `%option noyywrap nounput
/// noinput never-interactive`). A program older than the minimum is not used:
/// the build makes host-bison or host-flex, as it did before.
pub(crate) const PATCHES: [GaiaPatch; 7] = [
    GaiaPatch {
        name: "0001-package-pkg-utils-clone-per-package-trees-with-reflinks.patch",
        text: include_str!(
            "../patches/0001-package-pkg-utils-clone-per-package-trees-with-reflinks.patch"
        ),
        changes_outputs: false,
        versions: BOTH,
        options: &[],
    },
    GaiaPatch {
        name: "0002-package-avoid-shell-calls-while-parsing-the-Makefiles.patch",
        text: include_str!(
            "../patches/0002-package-avoid-shell-calls-while-parsing-the-Makefiles.patch"
        ),
        changes_outputs: false,
        versions: BOTH,
        options: &[],
    },
    GaiaPatch {
        name: "0003-support-dependencies-use-the-machine-s-bison-and-flex.patch",
        text: include_str!(
            "../patches/0003-support-dependencies-use-the-machine-s-bison-and-flex.patch"
        ),
        changes_outputs: true,
        versions: BOTH,
        options: &[],
    },
    GaiaPatch {
        name: "0004-linux-kernel-dtc-parser-uses-the-machine-s-bison-and-flex.patch",
        text: include_str!(
            "../patches/0004-linux-kernel-dtc-parser-uses-the-machine-s-bison-and-flex.patch"
        ),
        changes_outputs: true,
        versions: BOTH,
        options: &[],
    },
    GaiaPatch {
        name: "0005-package-rust-bump-to-version-1.99.0.patch",
        text: include_str!("../patches/0005-package-rust-bump-to-version-1.99.0.patch"),
        changes_outputs: true,
        versions: &["2026.08"],
        options: &[],
    },
    GaiaPatch {
        name: "0006-linux-build-with-LLVM-and-Rust-BR2_LINUX_KERNEL_LLVM.patch",
        text: include_str!(
            "../patches/0006-linux-build-with-LLVM-and-Rust-BR2_LINUX_KERNEL_LLVM.patch"
        ),
        changes_outputs: true,
        versions: &["2026.08"],
        options: &[
            "BR2_LINUX_KERNEL_LLVM",
            "BR2_PACKAGE_HOST_LLVM_PREBUILT",
            "BR2_PACKAGE_HOST_LLVM_PREBUILT_ARCH_SUPPORTS",
            "BR2_PACKAGE_HOST_RUST_BIN_SRC",
        ],
    },
    GaiaPatch {
        name: "0007-support-dependencies-use-the-machine-s-m4-when-new-enough.patch",
        text: include_str!(
            "../patches/0007-support-dependencies-use-the-machine-s-m4-when-new-enough.patch"
        ),
        changes_outputs: true,
        versions: BOTH,
        options: &[],
    },
];

/// Whether the patches are applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    On,
    Off,
}

/// The mode for the value of [`ENV`] (`None` when unset): unset, empty or
/// `on` is on, `off` is off, anything else is an error.
pub(crate) fn mode(value: Option<&str>) -> Result<Mode, String> {
    match value {
        None | Some("") | Some("on") => Ok(Mode::On),
        Some("off") => Ok(Mode::Off),
        Some(other) => Err(format!("{ENV} is {other:?}: it must be on or off")),
    }
}

/// The mode `host` asks for: what the command read from [`ENV`].
pub(crate) fn mode_of(host: &gaia_types::BuildrootHost) -> Result<Mode, String> {
    mode(Some(host.patches.as_str()))
}

/// A patched source: the tree in the store, and the names of the patches
/// applied to it, in [`PATCHES`] order.
pub(crate) struct Patched {
    pub tree: PathBuf,
    pub applied: Vec<String>,
}

/// The Buildroot version of the source at `src`: the `BR2_VERSION` its
/// `Makefile` exports (`export BR2_VERSION := 2026.08`).
pub(crate) fn buildroot_version(src: &Path) -> Result<String, String> {
    let file = src.join("Makefile");
    let text = fs::read_to_string(&file)
        .map_err(|e| format!("the Buildroot source's Makefile ({}): {e}", file.display()))?;
    text.lines()
        .find_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (name, value) = line.split_once(":=").or_else(|| line.split_once('='))?;
            (name.trim() == "BR2_VERSION").then(|| value.trim().to_string())
        })
        .filter(|version| !version.is_empty())
        .ok_or_else(|| {
            format!(
                "the Buildroot source's Makefile ({}) sets no BR2_VERSION",
                file.display()
            )
        })
}

/// The patches made for Buildroot `version`, in order; an error when none
/// is, saying where a version is added.
pub(crate) fn for_version(version: &str) -> Result<Vec<&'static GaiaPatch>, String> {
    let patches: Vec<&GaiaPatch> = PATCHES
        .iter()
        .filter(|patch| patch.versions.contains(&version))
        .collect();
    if patches.is_empty() {
        let mut known: Vec<&str> = PATCHES
            .iter()
            .flat_map(|patch| patch.versions.iter().copied())
            .collect();
        known.sort_unstable();
        known.dedup();
        return Err(format!(
            "Buildroot {version} is not a version Gaia's Buildroot patches are made for (they are made for {}): \
             add {version} to each patch's versions after checking it applies, in \
             crates/nodes/os-buildroot/src/patches.rs",
            known.join(", ")
        ));
    }
    Ok(patches)
}

/// Refuses a build of Buildroot `version` whose fragments set an option
/// that a patch not made for that version adds: the option would not
/// exist, and the build would lack what it asks for.
pub(crate) fn check_options(
    version: &str,
    fragments: &[gaia_types::ConfigFragment],
) -> Result<(), String> {
    for patch in PATCHES.iter().filter(|p| !p.versions.contains(&version)) {
        for option in patch.options {
            if let Some((fragment, line)) = crate::config::setting(fragments, option) {
                return Err(format!(
                    "{fragment}: `{line}` sets {option}, which Gaia's Buildroot patch {} adds; \
                     that patch is made for Buildroot {}, and this source is Buildroot {version}",
                    patch.name,
                    patch.versions.join(", ")
                ));
            }
        }
    }
    Ok(())
}

/// The key entry the choice of patches adds to a build's key, or `None` for
/// the default: no patch that changes outputs applied.
pub(crate) fn key_entry(mode: Mode, applied: &[String]) -> Option<String> {
    if mode == Mode::Off {
        return Some("off".into());
    }
    let mut lines = Vec::new();
    for patch in &PATCHES {
        if !applied.iter().any(|name| name == patch.name) {
            continue;
        }
        if patch.changes_outputs {
            lines.push(format!(
                "applied {} {}",
                patch.name,
                Digest::of_bytes(patch.text.as_bytes())
            ));
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The machine's programs an output-changing patch lets a build use in place
/// of Buildroot's own: the parser generators (0003, 0004) and m4 (0007).
const MACHINE_PARSERS: [&str; 3] = ["bison", "flex", "m4"];

/// Whether a patch that lets the build take the machine's parser generators
/// applied: every patch that changes outputs does that, and nothing else.
pub(crate) fn takes_machine_parsers(applied: &[String]) -> bool {
    PATCHES
        .iter()
        .any(|patch| patch.changes_outputs && applied.iter().any(|name| name == patch.name))
}

/// The first line of each parser generator's `--version` on the build's
/// PATH, or `none` for one that is not there: what the patched Buildroot
/// decides on, so a store made with one bison is not reused with another.
pub(crate) fn machine_parsers() -> Vec<(String, String)> {
    MACHINE_PARSERS
        .iter()
        .map(|program| {
            let line = Command::new(program)
                .arg("--version")
                .env_clear()
                .env("PATH", crate::PATH)
                .env("LC_ALL", "C")
                .output()
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| {
                    String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .next()
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "none".into());
            (program.to_string(), line)
        })
        .collect()
}

/// `entry` with one line per parser generator, `machine <program> <version
/// line>`.
pub(crate) fn with_parsers(entry: Option<String>, parsers: &[(String, String)]) -> Option<String> {
    let mut lines: Vec<String> = entry.into_iter().collect();
    for (program, version) in parsers {
        lines.push(format!("machine {program} {version}"));
    }
    Some(lines.join("\n"))
}

/// Reads a step's report: each line `applied <name>`.
pub(crate) fn parse_report(text: &str) -> Result<Vec<String>, String> {
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| match line.split_once(' ') {
            Some(("applied", name)) => Ok(name.to_string()),
            _ => Err(format!("the patches report has a line {line:?}")),
        })
        .collect()
}

/// The report text for the patches `applied`.
fn report_text(applied: &[String]) -> String {
    applied
        .iter()
        .map(|name| format!("applied {name}\n"))
        .collect()
}

/// Applies [`PATCHES`] to a copy of `source` (the store path of the
/// Buildroot tree, with digest `source_digest`) and returns the copy. The
/// copy is a step's output, keyed on the source's digest and the patches'
/// texts, so a copy made once is looked up after.
pub(crate) fn patched_source(
    store: &Store,
    cx: &Ctx,
    source: &Path,
    source_digest: Digest,
) -> Result<Patched, StepError> {
    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION).input("source", source_digest);
    for patch in &PATCHES {
        key = key.input(
            &format!("patch {}", patch.name),
            Digest::of_bytes(patch.text.as_bytes()),
        );
    }
    let made = Step::new(store, cx, NAME, key.finish())
        .ram_work(WORK_BYTES)
        .look_up_or_make(
            &[("tree", Path::new("tree")), ("report", Path::new(REPORT))],
            |work| make_patched(work, source),
        )?;
    let report = fs::read_to_string(store.path(&made.outputs["report"]))
        .map_err(|e| StepError::body(NAME, format!("the patches report: {e}")))?;
    let applied = parse_report(&report).map_err(|e| StepError::body(NAME, e))?;
    Ok(Patched {
        tree: store.path(&made.outputs["tree"]),
        applied,
    })
}

/// The body of [`patched_source`]: a copy of `source` in the step's
/// directory, the patches applied to it in turn, and the report.
fn make_patched(work: &mut Work<'_>, source: &Path) -> Result<(), StepError> {
    let dir = work.dir().to_path_buf();
    let tree = dir.join("tree");
    for (program, args) in copy_commands(source, &tree) {
        work.run(&Tool::new(program).args(args).env("PATH", crate::PATH))?;
    }
    let version = buildroot_version(&tree).map_err(|why| StepError::body(NAME, why))?;
    let applied = apply_all(&tree, &dir.join("patches"), &version)
        .map_err(|why| StepError::body(NAME, why))?;
    fs::write(dir.join(REPORT), report_text(&applied))
        .map_err(|e| StepError::body(NAME, format!("the patches report: {e}")))?;
    Ok(())
}

/// The commands that copy the source at `source` to `tree` for patching:
/// a copy that keeps each file's mode, since Buildroot runs its own scripts
/// (`support/scripts/*`) straight from its tree, and then the owner's write
/// permission on all of it, since the store's files are read-only and a
/// patch edits its copy.
fn copy_commands(source: &Path, tree: &Path) -> [(&'static str, Vec<String>); 2] {
    let (source, tree) = (source.display().to_string(), tree.display().to_string());
    [
        (
            "cp",
            vec![
                "-R".into(),
                "--reflink=auto".into(),
                "--preserve=mode".into(),
                source,
                tree.clone(),
            ],
        ),
        ("chmod", vec!["-R".into(), "u+w".into(), tree]),
    ]
}

/// Applies each patch made for Buildroot `version` to the tree at `tree`
/// in turn, writing the patch texts into `scratch` first. Returns the names
/// applied; a patch made for `version` that does not apply is an error that
/// names it, as is a version no patch is made for.
fn apply_all(tree: &Path, scratch: &Path, version: &str) -> Result<Vec<String>, String> {
    let patches = for_version(version)?;
    fs::create_dir_all(scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let mut applied = Vec::with_capacity(patches.len());
    for patch in patches {
        let file = scratch.join(patch.name);
        fs::write(&file, patch.text).map_err(|e| format!("{}: {e}", patch.name))?;
        apply_one(tree, &file).map_err(|why| {
            format!(
                "Gaia's Buildroot patch {} does not apply to Buildroot {version}, which it is made for: {why}",
                patch.name
            )
        })?;
        applied.push(patch.name.to_string());
    }
    Ok(applied)
}

/// Applies the patch in `file` to the tree at `tree`, strictly, to the
/// exact text: a dry run first, so a patch that does not apply leaves the
/// tree as it was, and the error is what `patch` said of it.
fn apply_one(tree: &Path, file: &Path) -> Result<(), String> {
    let dry = patch_command(tree, file).arg("--dry-run").output();
    let dry = dry.map_err(|e| format!("patch: {e}"))?;
    if !dry.status.success() {
        // Again without `-s`, for the files `patch` names.
        let mut loud = patch_command(tree, file);
        loud.arg("--dry-run");
        let loud: Vec<std::ffi::OsString> = loud
            .get_args()
            .filter(|arg| *arg != "-s")
            .map(|arg| arg.to_os_string())
            .collect();
        let dry = Command::new("patch")
            .args(loud)
            .current_dir(tree)
            .env_clear()
            .env("PATH", crate::PATH)
            .env("LC_ALL", "C")
            .output()
            .unwrap_or(dry);
        let said: Vec<String> = String::from_utf8_lossy(&dry.stdout)
            .lines()
            .chain(String::from_utf8_lossy(&dry.stderr).lines())
            .filter(|line| !line.trim().is_empty())
            .take(6)
            .map(str::to_string)
            .collect();
        return Err(said.join("; "));
    }
    let applied = patch_command(tree, file)
        .output()
        .map_err(|e| format!("patch: {e}"))?;
    if !applied.status.success() {
        return Err(format!(
            "patch failed after its dry run: {}",
            String::from_utf8_lossy(&applied.stdout).trim()
        ));
    }
    Ok(())
}

/// `patch` for `file` in `tree`, with the options Gaia applies patches with.
fn patch_command(tree: &Path, file: &Path) -> Command {
    let mut command = Command::new("patch");
    command
        .args(["-p1", "--fuzz=0", "--batch", "--forward", "-s"])
        .args(["--no-backup-if-mismatch", "-i"])
        .arg(file)
        .current_dir(tree)
        .env_clear()
        .env("PATH", crate::PATH)
        .env("LC_ALL", "C");
    command
}

/// Whether [`Mode::Off`] may build `src`: only a stand-in Buildroot, one
/// whose Makefile sets no `BR2_VERSION`. A real source would be built with
/// every patch dropped, which no build is to do quietly.
pub(crate) fn off_allowed(src: &Path) -> Result<(), String> {
    match buildroot_version(src) {
        Err(_) => Ok(()),
        Ok(version) => Err(format!(
            "{ENV}=off is for a stand-in Buildroot in a test, and this source is Buildroot {version}: \
             unset {ENV} to build it with the patches made for it"
        )),
    }
}

/// Makes `prepared`'s source the patched copy (or leaves the upstream one
/// for [`Mode::Off`]), and sets the key entry the choice makes. Every
/// Buildroot step of a build calls this before it keys or runs anything.
pub(crate) fn apply_to(
    store: &Store,
    cx: &Ctx,
    prepared: &mut crate::Prepared,
    mode: Mode,
) -> Result<(), StepError> {
    if mode == Mode::Off {
        off_allowed(&prepared.src).map_err(|why| StepError::body(NAME, why))?;
        prepared.patch_key = key_entry(mode, &[]);
        return Ok(());
    }
    let version = buildroot_version(&prepared.src).map_err(|why| StepError::body(NAME, why))?;
    check_options(&version, &prepared.fragments).map_err(|why| StepError::body(NAME, why))?;
    let patched = patched_source(store, cx, &prepared.src, prepared.src_digest)?;
    let entry = key_entry(mode, &patched.applied);
    prepared.patch_key = if takes_machine_parsers(&patched.applied) {
        with_parsers(entry, &machine_parsers())
    } else {
        entry
    };
    prepared.src = patched.tree;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The touched files of a Buildroot tree, from the fixtures of `version`.
    fn fixture(version: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(format!("buildroot-{version}"))
    }

    /// The files the shipped patches touch, relative to a Buildroot root.
    /// The files the patches change. The 2026.02.3 fixture has only the
    /// first six (0005 and 0006 are not made for it).
    const TOUCHED: [&str; 17] = [
        "package/pkg-utils.mk",
        "package/Makefile.in",
        "package/pkg-luarocks.mk",
        "package/dtc/dtc.mk",
        "support/dependencies/check-host-bison-flex.mk",
        "linux/linux.mk",
        "package/rust/rust.mk",
        "package/rust/rust.hash",
        "package/rust-bin/rust-bin.mk",
        "package/rust-bin/rust-bin.hash",
        "package/rustc/Config.in.host",
        "package/rust-bindgen/rust-bindgen.mk",
        "package/rust-bindgen/rust-bindgen.hash",
        "package/Config.in.host",
        "linux/Config.in",
        "package/autoconf/autoconf.mk",
        "package/libtool/libtool.mk",
    ];

    /// A copy of the fixture's touched files, in a new Buildroot root.
    fn copy_of(version: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for rel in TOUCHED {
            if !fixture(version).join(rel).exists() {
                continue;
            }
            let to = dir.path().join(rel);
            fs::create_dir_all(to.parent().expect("a parent")).expect("dirs");
            gaia_store::copy_file(fixture(version).join(rel), to).expect("copy fixture");
        }
        dir
    }

    /// The text of `rel` (a path under the Buildroot root) in `root`.
    fn text_of(root: &Path, rel: &str) -> String {
        fs::read_to_string(root.join(rel)).expect("read")
    }

    /// A package file of the fixtures: `file` under `package/`.
    fn read(dir: &Path, file: &str) -> String {
        text_of(dir, &format!("package/{file}"))
    }

    /// The fixture of `version` with the shipped patches 0003, 0004 and 0007
    /// applied: the trees the make tests run.
    fn patched_tree(version: &str) -> tempfile::TempDir {
        let tree = copy_of(version);
        let scratch = tempfile::tempdir().expect("tempdir");
        for index in [2, 3, 6] {
            let file = scratch.path().join(PATCHES[index].name);
            fs::write(&file, PATCHES[index].text).expect("write");
            apply_one(tree.path(), &file).unwrap_or_else(|why| {
                panic!("{} applies to {version}: {why}", PATCHES[index].name)
            });
        }
        tree
    }

    /// The names of `PATCHES` at `indices`.
    fn names(indices: &[usize]) -> Vec<String> {
        indices
            .iter()
            .map(|&i| PATCHES[i].name.to_string())
            .collect()
    }

    fn all() -> Vec<String> {
        PATCHES.iter().map(|p| p.name.to_string()).collect()
    }

    /// The patches made for 2026.02.3 (all but 0005 and 0006, which are
    /// made against 2026.08's Rust and kernel files) apply to it, and only
    /// they are listed.
    #[test]
    fn the_patches_made_for_buildroot_2026_02_3_apply_to_it() {
        let tree = copy_of("2026.02.3");
        let scratch = tempfile::tempdir().expect("tempdir");
        let applied = apply_all(
            tree.path(),
            scratch.path().join("patches").as_path(),
            "2026.02.3",
        )
        .expect("apply");
        assert_eq!(applied, names(&[0, 1, 2, 3, 6]));
        assert!(read(tree.path(), "pkg-utils.mk").contains("cp -a --reflink=auto"));
        assert!(read(tree.path(), "Makefile.in").contains("export PERL:=$(shell which perl)"));
        assert!(read(tree.path(), "pkg-luarocks.mk").contains("firstword"));
        assert!(
            text_of(tree.path(), "package/dtc/dtc.mk")
                .contains("HOST_DTC_DEPENDENCIES = $(BR2_BISON_HOST_DEPENDENCY)")
        );
        assert!(
            text_of(tree.path(), "support/dependencies/check-host-bison-flex.mk")
                .contains("BR2_BISON_HOST_MIN_VERSION = 3.8.2")
        );
        assert!(
            text_of(tree.path(), "linux/linux.mk")
                .contains("LINUX_DEPENDENCIES += $(BR2_BISON_HOST_DEPENDENCY)")
        );
        assert_m4_patched(tree.path());
    }

    /// 0007 applied in `tree`: the m4 choice exists, and host-autoconf and
    /// host-libtool take it.
    fn assert_m4_patched(tree: &Path) {
        assert!(
            text_of(tree, "support/dependencies/check-host-m4.mk")
                .contains("BR2_M4_HOST_MIN_VERSION = 1.4.21")
        );
        let autoconf = read(tree, "autoconf/autoconf.mk");
        assert!(
            autoconf
                .contains("HOST_AUTOCONF_DEPENDENCIES = $(BR2_M4_HOST_DEPENDENCY) host-libtool"),
            "{autoconf}"
        );
        assert!(
            autoconf.contains("ac_cv_path_M4=$(BR2_M4_HOST_BIN)"),
            "{autoconf}"
        );
        assert!(
            read(tree, "libtool/libtool.mk")
                .contains("HOST_LIBTOOL_DEPENDENCIES = $(BR2_M4_HOST_DEPENDENCY)")
        );
    }

    #[test]
    fn every_patch_applies_to_buildroot_2026_08() {
        let tree = copy_of("2026.08");
        let scratch = tempfile::tempdir().expect("tempdir");
        let applied = apply_all(tree.path(), scratch.path(), "2026.08").expect("apply");
        assert_eq!(applied, all());
        assert_m4_patched(tree.path());
        assert!(read(tree.path(), "pkg-utils.mk").contains("cp -a --reflink=auto"));
        assert!(read(tree.path(), "Makefile.in").contains("export PERL:=$(shell which perl)"));
        assert!(read(tree.path(), "pkg-luarocks.mk").contains("firstword"));
        assert!(
            text_of(tree.path(), "package/dtc/dtc.mk")
                .contains("HOST_DTC_DEPENDENCIES = $(BR2_BISON_HOST_DEPENDENCY)")
        );
        assert!(
            text_of(tree.path(), "support/dependencies/check-host-bison-flex.mk")
                .contains("BR2_BISON_HOST_MIN_VERSION = 3.8.2")
        );
        assert!(
            text_of(tree.path(), "linux/linux.mk")
                .contains("LINUX_DEPENDENCIES += $(BR2_BISON_HOST_DEPENDENCY)")
        );
        // 0005: Rust 1.99.0, the pinned archives' digests.
        assert!(read(tree.path(), "rust-bin/rust-bin.mk").contains("RUST_BIN_VERSION = 1.99.0"));
        let hashes = read(tree.path(), "rust-bin/rust-bin.hash");
        assert!(
            hashes.contains(
                "891c6366d7100feda0bca4c03ce63f3c9ac827cbebbc283e7433061d42c6a376  rust-1.99.0-x86_64-unknown-linux-gnu.tar.xz"
            ),
            "{hashes}"
        );
        // 0006: rust-src, the pinned LLVM, bindgen 0.73.2 and the kernel's option.
        assert!(
            hashes.contains(
                "3f1f9b7ed48f4596fc87889b7b3c61747336a55c9c22db1ab0c697e0aadb77aa  rust-src-1.99.0.tar.xz"
            ),
            "{hashes}"
        );
        assert!(read(tree.path(), "llvm-prebuilt/llvm-prebuilt.hash").contains(
            "f72edb0b36580ece7f52e23858f00c18fad4e87395ea7ad05d7e55c39f8fc78a  LLVM-23.1.5-Linux-X64.tar.xz"
        ));
        assert!(
            read(tree.path(), "rust-bindgen/rust-bindgen.mk")
                .contains("RUST_BINDGEN_VERSION = 0.73.2")
        );
        let linux = text_of(tree.path(), "linux/linux.mk");
        assert!(
            linux.contains("ifeq ($(BR2_LINUX_KERNEL_LLVM),y)"),
            "{linux}"
        );
        // The kernel links its host programs with -fuse-ld=lld when LLVM is
        // set, and HOSTCC is the machine's gcc: the pinned lld is named.
        assert!(
            linux.contains(
                r#"HOSTLDFLAGS="-B$(HOST_DIR)/opt/llvm-prebuilt/bin/ -fuse-ld=lld $(HOST_LDFLAGS)""#
            ),
            "{linux}"
        );
        // rustc gets HOSTCC unquoted as its linker, so HOSTCC is the
        // compiler alone, not Buildroot's compiler-and-flags string.
        assert!(linux.contains(r#"HOSTCC="$(HOSTCC_NOCCACHE)""#), "{linux}");
        assert!(linux.contains(r#"HOSTCFLAGS="$(subst -I/,"#), "{linux}");
        assert!(
            linux.contains("LLVM=$(HOST_DIR)/opt/llvm-prebuilt/bin/"),
            "{linux}"
        );
        assert!(text_of(tree.path(), "linux/Config.in").contains("config BR2_LINUX_KERNEL_LLVM\n"));
    }

    /// A patch made for the version that does not apply fails, naming the
    /// patch and the version: 0002 against a Makefile.in that differs from
    /// upstream (it was skipped, and the build went on without it).
    #[test]
    fn a_patch_made_for_the_version_that_does_not_apply_fails_naming_it() {
        let tree = copy_of("2026.08");
        let makefile = tree.path().join("package/Makefile.in");
        let text = fs::read_to_string(&makefile).expect("read");
        let changed = text.replace(
            "export PERL=$(shell which perl)",
            "export PERL=/usr/bin/perl",
        );
        assert_ne!(text, changed, "the fixture names the line");
        fs::write(&makefile, changed).expect("write");
        let scratch = tempfile::tempdir().expect("tempdir");
        let why = apply_all(tree.path(), scratch.path(), "2026.08").expect_err("fails");
        assert!(
            why.starts_with(&format!(
                "Gaia's Buildroot patch {} does not apply to Buildroot 2026.08, which it is made for: ",
                PATCHES[1].name
            )),
            "{why}"
        );
        assert!(why.contains("package/Makefile.in"), "patch's words: {why}");
    }

    /// The same for an output-changing patch: 0003 against a dtc.mk it was
    /// not made against.
    #[test]
    fn the_dtc_patch_fails_on_a_dtc_mk_it_does_not_match() {
        let tree = copy_of("2026.02.3");
        let file = tree.path().join("package/dtc/dtc.mk");
        let text = fs::read_to_string(&file).expect("read");
        let changed = text.replace(
            "HOST_DTC_DEPENDENCIES = host-bison",
            "HOST_DTC_DEPENDENCIES = host-bison-x",
        );
        assert_ne!(text, changed, "the fixture names the line");
        fs::write(&file, &changed).expect("write");
        let scratch = tempfile::tempdir().expect("tempdir");
        let why = apply_all(tree.path(), scratch.path(), "2026.02.3").expect_err("fails");
        assert!(
            why.starts_with(&format!(
                "Gaia's Buildroot patch {} does not apply to Buildroot 2026.02.3",
                PATCHES[2].name
            )),
            "{why}"
        );
    }

    /// A version no patch is made for fails before anything is applied,
    /// saying where to add it.
    #[test]
    fn a_version_no_patch_is_made_for_fails_saying_what_to_do() {
        let tree = copy_of("2026.08");
        let scratch = tempfile::tempdir().expect("tempdir");
        let why = apply_all(tree.path(), scratch.path(), "2027.02").expect_err("fails");
        assert_eq!(
            why,
            "Buildroot 2027.02 is not a version Gaia's Buildroot patches are made for (they are made for 2026.02.3, 2026.08): \
             add 2027.02 to each patch's versions after checking it applies, in crates/nodes/os-buildroot/src/patches.rs"
        );
        assert!(
            !read(tree.path(), "pkg-utils.mk").contains("cp -a --reflink=auto"),
            "nothing applied"
        );
    }

    /// The version is the `BR2_VERSION` the Makefile exports, as
    /// Buildroot's own Makefile writes it.
    #[test]
    fn the_version_is_read_from_the_makefile() {
        let dir = tempfile::tempdir().expect("tempdir");
        let makefile = dir.path().join("Makefile");
        fs::write(
            &makefile,
            "# Buildroot\nexport BR2_VERSION := 2026.02.3\nBR2_VERSION_EPOCH = 1781643700\nexport BR2_VERSION_FULL := $(BR2_VERSION)\n",
        )
        .expect("write");
        assert_eq!(buildroot_version(dir.path()).as_deref(), Ok("2026.02.3"));
        fs::write(&makefile, "all:\n").expect("write");
        let why = buildroot_version(dir.path()).expect_err("no version");
        assert!(why.contains("sets no BR2_VERSION"), "{why}");
        let none = tempfile::tempdir().expect("tempdir");
        assert!(buildroot_version(none.path()).is_err());
    }

    /// An option that a patch not made for the version adds is refused,
    /// naming the fragment, the line, the patch and its versions; set to
    /// `n`, unset, or on a version the patch is made for, it is not.
    #[test]
    fn an_option_of_a_patch_not_made_for_the_version_is_refused() {
        let fragment = |text: &str| {
            vec![gaia_types::ConfigFragment {
                name: "board.kernel".into(),
                text: text.into(),
            }]
        };
        let llvm = fragment("BR2_LINUX_KERNEL=y\nBR2_LINUX_KERNEL_LLVM=y\n");
        let why = check_options("2026.02.3", &llvm).expect_err("refused");
        assert_eq!(
            why,
            format!(
                "board.kernel: `BR2_LINUX_KERNEL_LLVM=y` sets BR2_LINUX_KERNEL_LLVM, which Gaia's Buildroot patch {} adds; \
                 that patch is made for Buildroot 2026.08, and this source is Buildroot 2026.02.3",
                PATCHES[5].name
            )
        );
        assert_eq!(check_options("2026.08", &llvm), Ok(()));
        assert_eq!(
            check_options(
                "2026.02.3",
                &fragment("# BR2_LINUX_KERNEL_LLVM is not set\n")
            ),
            Ok(())
        );
        assert_eq!(
            check_options(
                "2026.02.3",
                &fragment("BR2_LINUX_KERNEL_LLVM=y\nBR2_LINUX_KERNEL_LLVM=n\n")
            ),
            Ok(())
        );
        assert_eq!(
            check_options("2026.02.3", &fragment("BR2_LINUX_KERNEL=y\n")),
            Ok(())
        );
    }

    /// Every option a patch names is one its text adds, as `config NAME`.
    #[test]
    fn each_patchs_options_are_the_ones_it_adds() {
        for patch in &PATCHES {
            let mut added: Vec<&str> = patch
                .text
                .lines()
                .filter_map(|line| line.strip_prefix("+config "))
                .map(str::trim)
                .collect();
            added.sort_unstable();
            let mut named = patch.options.to_vec();
            named.sort_unstable();
            assert_eq!(named, added, "{}", patch.name);
        }
    }

    #[test]
    fn the_shipped_patches_are_git_format_patches() {
        // The texts are `git format-patch` output: a mail header and the
        // diff, one `diff` per touched file.
        for patch in &PATCHES {
            assert!(patch.text.starts_with("From: "), "{}", patch.name);
            assert!(patch.text.contains("\n---\n"), "{}", patch.name);
        }
    }

    /// Only the patch that changes outputs is in the key when all apply:
    /// its digest, so a build with it never shares a store entry with one
    /// without it.
    #[test]
    fn an_applied_output_changing_patch_is_in_the_key_by_its_digest() {
        let entry = key_entry(Mode::On, &all()).expect("an entry");
        let expected: Vec<String> = [2, 3, 4, 5, 6]
            .iter()
            .map(|&index| {
                format!(
                    "applied {} {}",
                    PATCHES[index].name,
                    Digest::of_bytes(PATCHES[index].text.as_bytes())
                )
            })
            .collect();
        assert_eq!(entry, expected.join("\n"));
        assert!(!entry.contains(PATCHES[0].name), "{entry}");
        assert!(!entry.contains(PATCHES[1].name), "{entry}");
    }

    /// The digest is of the patch text: a changed patch is a changed key.
    #[test]
    fn the_key_entry_changes_with_the_patch_text() {
        let entry = key_entry(Mode::On, &all()).expect("an entry");
        let other = format!("applied {} {}", PATCHES[2].name, Digest::of_bytes(b"other"));
        assert_ne!(entry, other);
    }

    /// A patch that changes no output adds nothing when it applies, so the
    /// two speed patches keep the keys they had.
    #[test]
    fn a_patch_that_changes_no_output_adds_nothing_when_it_applies() {
        for (index, patch) in PATCHES.iter().enumerate() {
            if patch.changes_outputs {
                continue;
            }
            let entry = key_entry(Mode::On, &all()).unwrap_or_default();
            assert!(!entry.contains(patch.name), "patch {index}: {entry}");
        }
    }

    /// A patch not made for the version is not in the key at all: a
    /// 2026.02.3 build's entry has the digests of what applied to it, and
    /// nothing of 0005 or 0006.
    #[test]
    fn a_patch_not_made_for_the_version_is_not_in_the_key() {
        let entry = key_entry(Mode::On, &names(&[0, 1, 2, 3, 6])).expect("an entry");
        let lines: Vec<&str> = entry.lines().collect();
        assert_eq!(lines.len(), 3, "{entry}");
        for (line, index) in lines.iter().zip([2, 3, 6]) {
            assert!(
                line.starts_with(&format!("applied {}", PATCHES[index].name)),
                "{entry}"
            );
        }
        assert!(!entry.contains("skipped"), "{entry}");
    }

    #[test]
    fn the_off_switch_is_in_the_key() {
        assert_eq!(key_entry(Mode::Off, &all()).as_deref(), Some("off"));
        assert_ne!(key_entry(Mode::Off, &[]), key_entry(Mode::On, &all()));
    }

    /// The machine's bison and flex are in the key when a patch that lets a
    /// build take them applied, by their version lines, and not otherwise.
    #[test]
    fn the_machines_parser_generators_are_in_the_key() {
        let all = all();
        assert!(takes_machine_parsers(&all));
        // Only the patches that change no output applied: Buildroot builds
        // its own bison and flex, and the machine's are no input.
        let plain: Vec<String> = PATCHES
            .iter()
            .filter(|p| !p.changes_outputs)
            .map(|p| p.name.to_string())
            .collect();
        assert!(!takes_machine_parsers(&plain));
        assert!(!takes_machine_parsers(&[]));

        let tools = |bison: &str| {
            vec![
                ("bison".to_string(), bison.to_string()),
                ("flex".to_string(), "flex 2.6.4".to_string()),
            ]
        };
        let entry = key_entry(Mode::On, &all);
        let new = with_parsers(entry.clone(), &tools("bison (GNU Bison) 3.8.2")).expect("entry");
        assert!(new.starts_with(entry.as_deref().expect("digests")), "{new}");
        assert!(
            new.ends_with("machine bison bison (GNU Bison) 3.8.2\nmachine flex flex 2.6.4"),
            "{new}"
        );
        let old = with_parsers(entry.clone(), &tools("bison (GNU Bison) 2.3"));
        let none = with_parsers(entry, &tools("none"));
        assert_ne!(Some(new.clone()), old);
        assert_ne!(Some(new), none);
        assert_ne!(old, none);
        // An entry with nothing else still names them.
        assert_eq!(
            with_parsers(None, &tools("none")).as_deref(),
            Some("machine bison none\nmachine flex flex 2.6.4")
        );
    }

    /// What this machine has is read as one line each, in a fixed order.
    #[test]
    fn the_machines_parser_generators_are_read_by_name() {
        let found = machine_parsers();
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["bison", "flex", "m4"]);
        for (name, line) in &found {
            assert!(!line.is_empty() && !line.contains('\n'), "{name}: {line:?}");
        }
    }

    /// The words `make` prints for `probe` (a makefile body, with the
    /// `$(info)` it ends with) in the patched tree of `version`, with
    /// `tools` on the PATH: each `(program, first line of --version)`. Only
    /// those tools and the text tools the probe's shell needs are on it.
    fn make_words(version: &str, probe: &str, tools: &[(&str, &str)]) -> String {
        let tree = patched_tree(version);
        let bin = tempfile::tempdir().expect("tempdir");
        for (program, line) in tools {
            let file = bin.path().join(program);
            fs::write(&file, format!("#!/bin/sh\necho '{line}'\n")).expect("write");
            let executable =
                <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755);
            fs::set_permissions(&file, executable).expect("mode");
        }
        let base = tempfile::tempdir().expect("tempdir");
        for program in ["sed", "sort", "head", "printf", "which"] {
            let found = ["/usr/bin", "/bin"]
                .iter()
                .map(|dir| Path::new(dir).join(program))
                .find(|path| path.is_file())
                .expect("a text tool");
            std::os::unix::fs::symlink(found, base.path().join(program)).expect("link");
        }
        let probe_file = tree.path().join("probe.mk");
        fs::write(&probe_file, probe).expect("probe");
        // Found before the PATH under test is set: the child's PATH is not
        // searched for its own program.
        let make = ["/usr/bin/make", "/bin/make"]
            .into_iter()
            .find(|path| Path::new(path).is_file())
            .expect("make");
        let path = format!("{}:{}", bin.path().display(), base.path().display());
        let output = Command::new(make)
            .args(["-s", "-f"])
            .arg(&probe_file)
            .current_dir(tree.path())
            .env("PATH", path)
            .output()
            .expect("make runs");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // Make leaves a space where an empty `$(if)` is: the words are what
        // matter.
        String::from_utf8(output.stdout)
            .expect("utf-8")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// host-autoconf's and host-libtool's dependencies and the m4 autoconf
    /// is configured with, with `tools` on the PATH.
    fn m4_choice(version: &str, tools: &[(&str, &str)]) -> String {
        make_words(
            version,
            "HOST_DIR := /host\ninclude support/dependencies/check-host-m4.mk\nhost-autotools-package :=\ninclude package/libtool/libtool.mk\ninclude package/autoconf/autoconf.mk\n$(info autoconf: $(HOST_AUTOCONF_DEPENDENCIES) | libtool: $(HOST_LIBTOOL_DEPENDENCIES) | m4: $(notdir $(BR2_M4_HOST_BIN)) $(findstring /host/,$(BR2_M4_HOST_BIN)))\n.DEFAULT_GOAL := probe\nprobe: ;\n",
            tools,
        )
    }

    /// The machine's m4 is used when it is GNU M4 1.4 at Buildroot's patch
    /// release or a later one (1.4.100 is later than 1.4.21), and host-m4 is
    /// built for an older one, another minor release, another m4 or none.
    #[test]
    fn host_autoconf_and_libtool_take_only_an_m4_at_least_buildroots() {
        let machine = "autoconf: host-libtool | libtool: | m4: m4";
        let built = "autoconf: host-m4 host-libtool | libtool: host-m4 | m4: m4 /host/";
        for version in ["2026.02.3", "2026.08"] {
            for (line, expected) in [
                ("m4 (GNU M4) 1.4.21", machine),
                ("m4 (GNU M4) 1.4.100", machine),
                ("m4 (GNU M4) 1.4.20", built),
                ("m4 (GNU M4) 1.5.0", built),
                ("m4 (BSD m4) 1.4.21", built),
            ] {
                assert_eq!(
                    m4_choice(version, &[("m4", line)]),
                    expected,
                    "{version}: {line}"
                );
            }
            assert_eq!(m4_choice(version, &[]), built, "{version}: no m4");
        }
    }

    /// The host dtc's dependencies: its own, with the machine's bison and
    /// flex when they are new enough.
    fn host_dtc_dependencies(version: &str, tools: &[(&str, &str)]) -> String {
        make_words(
            version,
            "BR2_PACKAGE_HOST_DTC := y\ninclude support/dependencies/check-host-bison-flex.mk\ninclude package/dtc/dtc.mk\n$(info $(HOST_DTC_DEPENDENCIES))\n.DEFAULT_GOAL := probe\nprobe: ;\n",
            tools,
        )
    }

    /// The kernel's host packages for its dtc parser, of a device tree
    /// kernel (`dts`) or of one without the option.
    fn kernel_parser_hosts(version: &str, dts: bool, tools: &[(&str, &str)]) -> String {
        let option = if dts { "y" } else { "" };
        make_words(
            version,
            &format!(
                "BR2_LINUX_KERNEL_DTS_SUPPORT := {option}\ninclude support/dependencies/check-host-bison-flex.mk\ninclude linux/linux.mk\n$(info $(filter host-bison host-flex,$(LINUX_DEPENDENCIES)))\n.DEFAULT_GOAL := probe\nprobe: ;\n"
            ),
            tools,
        )
    }

    /// The machine's bison and flex are used when they are at least the
    /// versions Buildroot builds, and compared as versions (3.10 is newer
    /// than 3.8.2). An older one, or none, gets its host package.
    #[test]
    fn the_host_dtc_takes_only_bison_and_flex_at_least_buildroots_versions() {
        let new_bison = "bison (GNU Bison) 3.8.2";
        let new_flex = "flex 2.6.4";
        for version in ["2026.02.3", "2026.08"] {
            assert_eq!(
                host_dtc_dependencies(version, &[("bison", new_bison), ("flex", new_flex)]),
                "host-pkgconf",
                "{version}"
            );
            assert_eq!(
                host_dtc_dependencies(
                    version,
                    &[("bison", "bison (GNU Bison) 3.10"), ("flex", new_flex)]
                ),
                "host-pkgconf",
                "{version}"
            );
            assert_eq!(
                host_dtc_dependencies(
                    version,
                    &[("bison", "bison (GNU Bison) 2.3"), ("flex", new_flex)]
                ),
                "host-bison host-pkgconf",
                "{version}"
            );
            assert_eq!(
                host_dtc_dependencies(version, &[("bison", new_bison), ("flex", "flex 2.5.35")]),
                "host-flex host-pkgconf",
                "{version}"
            );
            assert_eq!(
                host_dtc_dependencies(version, &[]),
                "host-bison host-flex host-pkgconf",
                "{version}"
            );
        }
    }

    /// The kernel's dtc parser: none of the host packages when the machine
    /// has new enough tools, the missing or old ones built otherwise, and
    /// nothing at all for a kernel without a device tree option.
    #[test]
    fn the_kernel_parser_takes_only_bison_and_flex_at_least_buildroots_versions() {
        let new_bison = "bison (GNU Bison) 3.8.2";
        let new_flex = "flex 2.6.4";
        for version in ["2026.02.3", "2026.08"] {
            let new = [("bison", new_bison), ("flex", new_flex)];
            assert_eq!(kernel_parser_hosts(version, true, &new), "", "{version}");
            assert_eq!(
                kernel_parser_hosts(
                    version,
                    true,
                    &[("bison", "bison (GNU Bison) 2.3"), ("flex", new_flex)]
                ),
                "host-bison",
                "{version}"
            );
            assert_eq!(
                kernel_parser_hosts(
                    version,
                    true,
                    &[("bison", new_bison), ("flex", "flex 2.5.35")]
                ),
                "host-flex",
                "{version}"
            );
            assert_eq!(
                kernel_parser_hosts(version, true, &[]),
                "host-bison host-flex",
                "{version}"
            );
            assert_eq!(kernel_parser_hosts(version, false, &[]), "", "{version}");
        }
    }

    #[test]
    fn off_is_refused_for_a_real_buildroot_and_allowed_for_a_stand_in() {
        for version in ["2026.02.3", "2026.08"] {
            let real = tempfile::tempdir().expect("tempdir");
            let makefile = format!("export BR2_VERSION := {version}\n");
            fs::write(real.path().join("Makefile"), makefile).expect("Makefile");
            let why = off_allowed(real.path()).expect_err("a real source");
            assert_eq!(
                why,
                format!(
                    "{ENV}=off is for a stand-in Buildroot in a test, and this source is Buildroot {version}: \
                     unset {ENV} to build it with the patches made for it"
                )
            );
        }
        let stand_in = tempfile::tempdir().expect("tempdir");
        assert_eq!(off_allowed(stand_in.path()), Ok(()));
        fs::write(stand_in.path().join("Makefile"), "all:\n\ttrue\n").expect("Makefile");
        assert_eq!(off_allowed(stand_in.path()), Ok(()));
    }

    #[test]
    fn the_mode_is_on_unless_off_is_asked_for() {
        assert_eq!(mode(None), Ok(Mode::On));
        assert_eq!(mode(Some("")), Ok(Mode::On));
        assert_eq!(mode(Some("on")), Ok(Mode::On));
        assert_eq!(mode(Some("off")), Ok(Mode::Off));
        let why = mode(Some("0")).expect_err("not a mode");
        assert!(why.contains(ENV), "{why}");
    }

    #[test]
    fn the_report_reads_back_what_it_wrote() {
        let applied = vec!["a.patch".to_string(), "b.patch".to_string()];
        let text = report_text(&applied);
        assert_eq!(parse_report(&text).expect("parse"), applied);
        assert!(parse_report("maybe a.patch\n").is_err());
        assert!(
            parse_report("skipped a.patch\n").is_err(),
            "a report of 2 is not read"
        );
    }

    /// The copy a patch edits keeps what the source could run and can be
    /// written: a read-only script of the source is still a script.
    #[test]
    fn the_copy_keeps_the_exec_bit_and_can_be_written() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("source");
        fs::create_dir_all(source.join("support/scripts")).expect("dirs");
        let script = source.join("support/scripts/mkmakefile");
        fs::write(&script, "#!/bin/sh\n").expect("script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o555)).expect("mode");
        let plain = source.join("Makefile");
        fs::write(&plain, "all:\n").expect("file");
        fs::set_permissions(&plain, fs::Permissions::from_mode(0o444)).expect("mode");
        let tree = dir.path().join("tree");
        for (program, args) in copy_commands(&source, &tree) {
            let status = std::process::Command::new(program)
                .args(&args)
                .status()
                .expect("run");
            assert!(status.success(), "{program} {args:?}");
        }
        let mode = |path: &Path| fs::metadata(path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&tree.join("support/scripts/mkmakefile")), 0o755);
        assert_eq!(mode(&tree.join("Makefile")), 0o644);
    }
}
