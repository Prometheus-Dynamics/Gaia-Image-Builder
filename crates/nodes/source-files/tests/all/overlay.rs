//! `gaia.source.overlay`: the files a keep list names copied from one tree
//! over another, and nothing else.

use gaia_source_files::source_overlay;
use gaia_step::{Ctx, Store};
use gaia_types::Tree;
use std::path::{Path, PathBuf};

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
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

    fn tree(&self, name: &str, files: &[(&str, &str)], links: &[(&str, &str)]) -> Tree {
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir).expect("mkdir");
        for (path, text) in files {
            write(&dir.join(path), text);
        }
        for (path, target) in links {
            std::os::unix::fs::symlink(target, dir.join(path)).expect("link");
        }
        let store = Store::open(&self.store).expect("store");
        Tree {
            object: store.put_tree(&dir).expect("put").into(),
            entries: Vec::new(),
        }
    }

    fn overlaid(
        &self,
        source: &Tree,
        overlay: &Tree,
        path: &str,
        keep: &str,
    ) -> Result<PathBuf, String> {
        let out = source_overlay(
            &self.store,
            source.clone(),
            overlay.clone(),
            path,
            keep,
            &Ctx::new(),
        )
        .map_err(|e| e.to_string())?;
        let store = Store::open(&self.store).expect("store");
        Ok(out.object.path_in(&store).expect("in store"))
    }
}

/// U-Boot as upstream has it, and a vendor SDK's overlay directory of it:
/// a changed file, new board files, a link, and files the board does not
/// take.
fn uboot_and_sdk(f: &Fixture) -> (Tree, Tree) {
    let uboot = f.tree(
        "u-boot",
        &[
            ("Makefile", "upstream\n"),
            ("arch/riscv/Kconfig", "upstream riscv\n"),
            ("drivers/mmc/mmc.c", "upstream mmc\n"),
        ],
        &[],
    );
    let base = "boot/uboot/u-boot-2022.10-overlay";
    let at = |p: &str| format!("{base}/{p}");
    let sdk = f.tree(
        "sdk",
        &[
            (&at("drivers/mmc/mmc.c"), "vendor mmc\n"),
            (&at("drivers/mmc/k230_sdhci.c"), "vendor sdhci\n"),
            (&at("board/canaan/k230d/Kconfig"), "k230d\n"),
            (&at("board/canaan/k230d/sub/board.c"), "k230d board\n"),
            (&at("board/canaan/k230_evb/Kconfig"), "evb\n"),
            (&at("arch/riscv/Kconfig"), "vendor riscv\n"),
            (&at("include/configs/k230d.h"), "config\n"),
            ("README", "the SDK\n"),
        ],
        &[],
    );
    std::os::unix::fs::symlink(
        "k230d.h",
        f.root.join("sdk").join(at("include/configs/k230d-link.h")),
    )
    .expect("link");
    // Put again with the link.
    let store = Store::open(&f.store).expect("store");
    let sdk = Tree {
        object: store.put_tree(&f.root.join("sdk")).expect("put").into(),
        ..sdk
    };
    (uboot, sdk)
}

const PATH: &str = "boot/uboot/u-boot-2022.10-overlay";

fn read(dir: &Path, path: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(path)).ok()
}

#[test]
fn the_kept_files_are_laid_over_the_source_and_nothing_else() {
    let f = Fixture::new();
    let (uboot, sdk) = uboot_and_sdk(&f);
    let keep = "# K230D: what the board needs of Canaan's overlay\n\
                drivers/mmc/*.c\n\
                board/canaan/k230d/**   # the board's directory\n\
                include/configs/k230d*.h\n";
    let out = f.overlaid(&uboot, &sdk, PATH, keep).expect("overlays");
    // Replaced, added, and the link kept as a link.
    assert_eq!(
        read(&out, "drivers/mmc/mmc.c").as_deref(),
        Some("vendor mmc\n")
    );
    assert_eq!(
        read(&out, "drivers/mmc/k230_sdhci.c").as_deref(),
        Some("vendor sdhci\n")
    );
    assert_eq!(
        read(&out, "board/canaan/k230d/sub/board.c").as_deref(),
        Some("k230d board\n")
    );
    assert_eq!(
        std::fs::read_link(out.join("include/configs/k230d-link.h")).expect("a link"),
        Path::new("k230d.h")
    );
    // Not on the list: the source's own, or absent.
    assert_eq!(
        read(&out, "arch/riscv/Kconfig").as_deref(),
        Some("upstream riscv\n")
    );
    assert_eq!(read(&out, "Makefile").as_deref(), Some("upstream\n"));
    assert!(!out.join("board/canaan/k230_evb").exists());
    assert!(!out.join("README").exists());
    // The same inputs are the same step.
    assert_eq!(f.overlaid(&uboot, &sdk, PATH, keep).expect("again"), out);
}

#[test]
fn a_line_that_matches_nothing_fails_by_its_number() {
    let f = Fixture::new();
    let (uboot, sdk) = uboot_and_sdk(&f);
    let err = f
        .overlaid(
            &uboot,
            &sdk,
            PATH,
            "drivers/mmc/*.c\nboard/canaan/k230/Kconfig\n# end\nlib/*.c\n",
        )
        .expect_err("stale lines");
    assert!(
        err.contains("line 2 `board/canaan/k230/Kconfig`, line 4 `lib/*.c`"),
        "{err}"
    );
    let err = f
        .overlaid(&uboot, &sdk, "boot/uboot/u-boot-2024", "drivers/mmc/*.c\n")
        .expect_err("no such directory");
    assert!(
        err.contains("no directory `boot/uboot/u-boot-2024`"),
        "{err}"
    );
    let err = f
        .overlaid(&uboot, &sdk, PATH, "../x\n")
        .expect_err("outside");
    assert!(err.contains("line 1: `../x` is not a path inside"), "{err}");
}

#[test]
fn a_file_over_a_directory_of_the_source_fails() {
    let f = Fixture::new();
    let uboot = f.tree("u-boot", &[("board/canaan/README", "x\n")], &[]);
    let sdk = f.tree("sdk", &[("board/canaan", "a file\n")], &[]);
    let err = f
        .overlaid(&uboot, &sdk, "", "board/canaan\n")
        .expect_err("dir in the way");
    assert!(
        err.contains("board/canaan: the source has a directory where the overlay has a file"),
        "{err}"
    );
}

#[test]
fn globs_match_within_a_component_and_double_star_across() {
    let f = Fixture::new();
    let uboot = f.tree("u-boot", &[("Makefile", "upstream\n")], &[]);
    let sdk = f.tree(
        "sdk",
        &[
            ("arch/riscv/dts/k230d.dts", "a\n"),
            ("k230d.dts", "b\n"),
            ("drivers/mmc/host/k230_sdhci.c", "c\n"),
            ("drivers/k230_x.c", "d\n"),
            ("include/configs/k230d.h", "e\n"),
            ("include/configs/k230.h", "f\n"),
            ("board/canaan/k230d/sub/Kconfig", "g\n"),
            ("board/canaan/k230d/Kconfig", "h\n"),
            ("lib/a.c", "i\n"),
        ],
        &[],
    );
    let keep = "**/*.dts\n\
                drivers/**/k230_*.c\n\
                include/configs/k230?.h\n\
                board/canaan/*/Kconfig\n";
    let out = f.overlaid(&uboot, &sdk, "", keep).expect("overlays");
    let has = |p: &str| out.join(p).exists();
    // `**` takes zero or more components; `*` and `?` stay in one.
    for kept in [
        "arch/riscv/dts/k230d.dts",
        "k230d.dts",
        "drivers/mmc/host/k230_sdhci.c",
        "drivers/k230_x.c",
        "include/configs/k230d.h",
        "board/canaan/k230d/Kconfig",
    ] {
        assert!(has(kept), "{kept} not kept");
    }
    for not in [
        "include/configs/k230.h",
        "board/canaan/k230d/sub/Kconfig",
        "lib/a.c",
    ] {
        assert!(!has(not), "{not} kept");
    }
}

#[test]
fn a_keep_list_takes_comments_and_refuses_paths_outside_or_nothing() {
    let f = Fixture::new();
    let (uboot, sdk) = uboot_and_sdk(&f);
    for bad in ["/etc/x", "a/../b", "a//b", "./a"] {
        let err = f.overlaid(&uboot, &sdk, PATH, bad).expect_err(bad);
        assert!(
            err.contains("line 1:") && err.contains("is not a path inside"),
            "{bad}: {err}"
        );
    }
    let err = f
        .overlaid(&uboot, &sdk, PATH, "# nothing\n\n")
        .expect_err("empty");
    assert!(err.contains("the keep list names no file"), "{err}");
}

/// A kept file keeps its mode: a script the build runs directly stays
/// executable, over the source's plain file of the same name.
#[test]
fn a_kept_file_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let uboot = f.tree("u-boot", &[("arch/riscv/cpu/k230/ddr.sh", "old\n")], &[]);
    let sdk_dir = f.root.join("sdk");
    write(&sdk_dir.join("arch/riscv/cpu/k230/ddr.sh"), "#!/bin/sh\n");
    write(&sdk_dir.join("arch/riscv/cpu/k230/ddr.c"), "c\n");
    let script = sdk_dir.join("arch/riscv/cpu/k230/ddr.sh");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let store = Store::open(&f.store).expect("store");
    let sdk = Tree {
        object: store.put_tree(&sdk_dir).expect("put").into(),
        entries: Vec::new(),
    };
    let out = f
        .overlaid(&uboot, &sdk, "", "arch/riscv/cpu/**\n")
        .expect("overlays");
    let mode = |p: &str| {
        std::fs::metadata(out.join(p))
            .expect("stat")
            .permissions()
            .mode()
            & 0o7777
    };
    assert_eq!(mode("arch/riscv/cpu/k230/ddr.sh"), 0o755);
    assert_eq!(mode("arch/riscv/cpu/k230/ddr.c"), 0o644);
}
