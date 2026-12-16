//! A git source's locked commit in a make build: `GAIA_SOURCE_REV_<NAME>`
//! for each git source, and `@source-rev:<name>@` in the build's `env`. A
//! source mounted without `.git` cannot tell its commit itself.

use crate::git_objects::{dep_repo, gaia, made, ok, product, root};
use crate::prefetch::{available, write};
use std::path::Path;

/// The build writes what it sees: the git source's variable, the one the
/// component maps from the token, and the path sources' (none).
const MAKEFILE: &str = "all:\n\tmkdir -p $(OUT)\n\techo \"$$GAIA_SOURCE_REV_DEP\" > $(OUT)/dep\n\techo \"$$DEP_REV\" > $(OUT)/mapped\n\techo \"$${GAIA_SOURCE_REV_SRC-unset} $${GAIA_SOURCE_REV_ROOT-unset}\" > $(OUT)/others\n";

/// The product with `env` added to the build, `dep` at `commit`.
fn with_env(dir: &Path, commit: &str, env: &str) {
    product(dir, commit, false, MAKEFILE);
    let file = dir.join("components/app/component.toml");
    let text = std::fs::read_to_string(&file).expect("read");
    write(&file, &format!("{text}env = {{ {env} }}\n"));
}

/// The commit the lock records for `app.dep`.
fn locked(dir: &Path) -> String {
    let lock: toml::Table = std::fs::read_to_string(dir.join("gaia.lock"))
        .expect("lock")
        .parse()
        .expect("toml");
    lock["source"]["app.dep"]["commit"]
        .as_str()
        .expect("a commit")
        .to_string()
}

#[test]
fn a_make_build_sees_the_locked_commit_of_each_git_source() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    let (commit, _) = dep_repo(dir);
    with_env(dir, &commit, "DEP_REV = \"rev @source-rev:dep@.\"");
    root(&dir.join("components/app/root"), false);
    ok(&gaia(dir, &["lock", "product.toml"]));
    assert_eq!(locked(dir), commit, "the lock records it");
    ok(&gaia(
        dir,
        &["build", "product.toml", "--until", "app.build"],
    ));
    let out = made(dir, "gaia.build.make", "out");
    let read = |name: &str| std::fs::read_to_string(out.join(name)).expect("written");
    assert_eq!(read("dep"), format!("{commit}\n"), "the exact locked SHA");
    assert_eq!(read("mapped"), format!("rev {commit}.\n"), "the token");
    assert_eq!(
        read("others"),
        "unset unset\n",
        "a path source has no variable"
    );
}

#[test]
fn a_token_that_names_no_git_source_or_gaias_own_name_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    let (commit, _) = dep_repo(dir);
    std::fs::create_dir_all(dir.join("components/app/root")).expect("mkdir");
    for (env, key, says) in [
        (
            "X = \"@source-rev:root@\"",
            "build.env.X",
            "root is not a git source, so it has no commit",
        ),
        (
            "X = \"@source-rev:nope@\"",
            "build.env.X",
            "no source nope; the sources are dep, root, src",
        ),
        (
            "X = \"@source-rev:dep\"",
            "build.env.X",
            "has no closing `@`",
        ),
        (
            "GAIA_SOURCE_REV_DEP = \"0\"",
            "build.env.GAIA_SOURCE_REV_DEP",
            "a git source's locked commit, which Gaia sets",
        ),
    ] {
        with_env(dir, &commit, env);
        // `gaia validate` refuses a token that names no git source; Gaia's
        // own names are refused when planned.
        let out = gaia(dir, &["validate", "components/app/component.toml"]);
        if env.contains("@source-rev:") {
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(!out.status.success(), "{env}: validate refused");
            assert!(err.contains(key) && err.contains(says), "{env}: {err}");
            continue;
        }
        ok(&gaia(dir, &["lock", "product.toml"]));
        let out = gaia(dir, &["plan", "product.toml"]);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success(), "{env}: refused");
        assert!(err.contains(key) && err.contains(says), "{env}: {err}");
    }
}
