//! A `gaia lock` run and a build of the same product: a build that finds a
//! lock run in progress fails at once and names it, leaving the lock as it
//! is; a lock run waits for a build that is reading the lock, and refuses
//! another lock run.

use crate::git_objects::{dep_repo, gaia, ok, product};
use std::path::Path;
use std::process::{Command, Stdio};

fn project(dir: &Path) {
    let (commit, _) = dep_repo(dir);
    product(dir, &commit, false, "all:\n\tmkdir -p $(OUT)\n");
    std::fs::create_dir_all(dir.join("components/app/root")).expect("mkdir");
    ok(&gaia(dir, &["lock", "product.toml"]));
}

#[test]
fn a_build_during_a_lock_run_fails_at_once_and_names_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    project(dir);
    let lock = dir.join("gaia.lock");
    let before = std::fs::read(&lock).expect("lock");
    let held = gaia_lock::guard::write(&lock, "gaia lock product.toml --update app.prefetch")
        .expect("held");
    let holder = gaia_lock::guard::holder_path(&lock);
    assert!(holder.is_file(), "the run names itself beside the lock");
    let pid = std::process::id();
    for args in [
        &["plan", "product.toml"][..],
        &["build", "product.toml", "--until", "app.build"],
    ] {
        let start = std::time::Instant::now();
        let out = gaia(dir, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(
            err.contains("`gaia lock` is recording it now")
                && err.contains(&format!(
                    "pid {pid}: gaia lock product.toml --update app.prefetch"
                )),
            "{args:?}: {err}"
        );
        assert!(start.elapsed().as_secs() < 10, "at once, no waiting");
    }
    // Another lock run is refused too, naming the first.
    let out = gaia(dir, &["lock", "product.toml"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("another `gaia lock` is recording it now")
            && err.contains(&format!("pid {pid}")),
        "{err}"
    );
    assert_eq!(std::fs::read(&lock).expect("lock"), before, "left as it is");
    drop(held);
    assert!(!holder.exists(), "the note goes with the run");
    ok(&gaia(dir, &["plan", "product.toml"]));
}

#[test]
fn a_lock_run_waits_for_a_build_reading_the_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    project(dir);
    let lock = dir.join("gaia.lock");
    let reading = gaia_lock::guard::read(&lock).expect("read");
    // Two builds may read it at once.
    let other = gaia_lock::guard::read(&lock).expect("a second reader");
    drop(other);
    let mut run = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(["lock", "product.toml"])
        .current_dir(dir)
        .env("GAIA_STORE", dir.join("store"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env_remove("XDG_CACHE_HOME")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("runs");
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        run.try_wait().expect("status").is_none(),
        "the lock run waits while the lock is read"
    );
    drop(reading);
    let out = run.wait_with_output().expect("waits");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!gaia_lock::guard::holder_path(&lock).exists());
}
