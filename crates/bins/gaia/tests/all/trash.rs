//! The store's trash is bounded by the builds themselves: a step's work
//! directory is moved there when the step ends, and each build empties it
//! when it ends, so the second build leaves no more than the first. With no
//! such end the trash of one store grew to four million files.

use crate::prefetch::{available, fixture, write};
use std::path::Path;
use std::process::Command;

/// Runs `gaia` with every work directory on the store's disk (one in RAM
/// never reaches the trash), and returns whether it succeeded and how many
/// trees the trash holds afterwards.
fn gaia(dir: &Path, args: &[&str]) -> (bool, usize) {
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(args)
        .current_dir(dir)
        .env("GAIA_STORE", dir.join("store"))
        .env("GAIA_WORK_DIR", "disk")
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("runs");
    println!("$ gaia {}", args.join(" "));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    let trash = std::fs::read_dir(dir.join("store/trash")).expect("trash");
    (out.status.success(), trash.count())
}

#[test]
fn a_build_leaves_nothing_in_the_trash() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    fixture(dir);
    let build = ["build", "product.toml", "--until", "app.build"];

    // The lock's own run of the prefetch is a build too.
    let (ok, locked) = gaia(dir, &["lock", "product.toml"]);
    assert!(ok);
    assert_eq!(locked, 0, "after the lock");

    // What a build that was killed left (no process has this pid).
    write(&dir.join("store/trash/999999999-0-1/out/f"), "f");
    let (ok, first) = gaia(dir, &build);
    assert!(ok);
    assert_eq!(
        first, 0,
        "the first build's, and the killed one's before it"
    );

    // A second build that makes something.
    let makefile = dir.join("components/app/src/Makefile");
    write(
        &makefile,
        "all:\n\tmkdir -p $(OUT)\n\techo two > $(OUT)/app\n",
    );
    let (ok, second) = gaia(dir, &build);
    assert!(ok);
    assert!(second <= first, "{second} trees after the second build");

    // One that fails.
    write(&makefile, "all:\n\techo three > $(OUT)/app\n\tfalse\n");
    let (ok, failed) = gaia(dir, &build);
    assert!(!ok);
    assert_eq!(failed, 0, "after a build that failed");
}
