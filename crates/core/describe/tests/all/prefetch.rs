//! A component's `[prefetch]` and a make build's `env` and `outputs`: what
//! is refused, with the key it is refused at, and the digest of the
//! prefetch's description the lock checks.

use gaia_describe::{Component, Error};
use gaia_lock::Want;
use std::path::Path;

const BASE: &str = "version = 1\nname = \"app\"\n[sources.src]\ngit = \"https://example.org/app.git\"\nref = \"main\"\n[sources.root]\nimage = \"docker.io/library/debian:trixie-slim\"\n[build]\nbuilder = \"make\"\nsource = \"src\"\n";

const PREFETCH: &str = "[prefetch]\nbuilder = \"make\"\nsource = \"src\"\nnetwork = true\nenv = { GRADLE_USER_HOME = \"/work/out/gradle\" }\noutputs = [\"gradle\"]\n";

fn read(dir: &Path, text: &str) -> Result<Component, Error> {
    let path = dir.join("component.toml");
    std::fs::write(&path, text).expect("write");
    Component::read(&path)
}

fn refused(text: &str, key: &str, says: &str) {
    let dir = tempfile::tempdir().expect("tempdir");
    let error = read(dir.path(), text).expect_err(key);
    println!("{error}");
    assert_eq!(error.key, key, "{error}");
    assert!(error.message.contains(says), "{error}");
}

fn inputs(text: &str) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let component = read(dir.path(), text).expect("reads");
    let wants = component.wants();
    let fixed: Vec<_> = wants
        .iter()
        .filter_map(|(name, want)| match want {
            Want::Fixed { inputs } => Some((name.clone(), inputs.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(fixed.len(), 1, "{wants:?}");
    assert_eq!(fixed[0].0, "app.prefetch");
    fixed[0].1.clone()
}

#[test]
fn a_prefetch_is_wanted_by_the_digest_of_its_description() {
    let first = inputs(&format!("{BASE}{PREFETCH}"));
    assert!(first.starts_with("sha256:") && first.len() == 71, "{first}");
    assert_eq!(
        inputs(&format!("{BASE}{PREFETCH}")),
        first,
        "the same description"
    );
    for changed in [
        PREFETCH.replace("/work/out/gradle", "/work/out/g"),
        PREFETCH.replace("[\"gradle\"]", "[\"gradle\", \"more\"]"),
        format!("{PREFETCH}settings = {{ targets = \"fetch\" }}\n"),
    ] {
        assert_ne!(inputs(&format!("{BASE}{changed}")), first, "{changed}");
    }
    // A source the prefetch takes, described otherwise.
    assert_ne!(
        inputs(&format!(
            "{}{PREFETCH}",
            BASE.replace("ref = \"main\"", "ref = \"v2\"")
        )),
        first
    );
    // No prefetch, nothing fixed wanted.
    let dir = tempfile::tempdir().expect("tempdir");
    let wants = read(dir.path(), BASE).expect("reads").wants();
    assert!(
        !wants
            .iter()
            .any(|(_, want)| matches!(want, Want::Fixed { .. })),
        "{wants:?}"
    );
}

#[test]
fn only_a_prefetch_reaches_the_network() {
    refused(
        &BASE.replace("source = \"src\"\n", "source = \"src\"\nnetwork = true\n"),
        "build.network",
        "a build is offline",
    );
    refused(
        &format!("{BASE}{}", PREFETCH.replace("network = true\n", "")),
        "prefetch.network",
        "write `network = true`",
    );
    refused(
        &format!(
            "{BASE}{}",
            PREFETCH.replace("builder = \"make\"", "builder = \"rust\"")
        ),
        "prefetch.builder",
        "a prefetch is a make build",
    );
    refused(
        &format!(
            "{BASE}{}",
            PREFETCH.replace("source = \"src\"", "source = \"nowhere\"")
        ),
        "prefetch.source",
        "nowhere",
    );
    refused(
        &format!(
            "{}{PREFETCH}",
            BASE.replace("[build]\nbuilder = \"make\"\nsource = \"src\"\n", "")
        ),
        "prefetch",
        "this component has no make build",
    );
    refused(
        &format!(
            "{}[sources.prefetch]\ngit = \"https://example.org/p.git\"\nref = \"main\"\n{PREFETCH}",
            BASE
        ),
        "sources.prefetch",
        "/deps/prefetch",
    );
}

#[test]
fn env_and_outputs_are_checked_where_they_are_written() {
    refused(
        &format!("{BASE}env = {{ OUT = \"/x\" }}\n"),
        "build.env.OUT",
        "the builder's own",
    );
    refused(
        &format!("{BASE}env = {{ \"A-B\" = \"x\" }}\n"),
        "build.env.A-B",
        "not a variable's name",
    );
    refused(
        &format!("{BASE}outputs = [\"bin/app\", \"../up\"]\n"),
        "build.outputs[1]",
        "../up",
    );
    refused(
        &format!("{BASE}outputs = [\"/abs\"]\n"),
        "build.outputs[0]",
        "/abs",
    );
    refused(
        &format!("{BASE}{}", PREFETCH.replace("GRADLE_USER_HOME", "PATH")),
        "prefetch.env.PATH",
        "the builder's own",
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let component = read(
        dir.path(),
        &format!("{BASE}env = {{ CFLAGS = \"-O2\" }}\noutputs = [\"bin/app\"]\n"),
    )
    .expect("reads");
    let build = component.build.expect("a build");
    assert_eq!(build.env["CFLAGS"], "-O2");
    assert_eq!(build.outputs, ["bin/app"]);
}
