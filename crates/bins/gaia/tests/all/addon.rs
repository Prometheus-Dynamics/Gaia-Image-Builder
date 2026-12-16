//! A package's member files: text has its settings expanded, a file in a
//! table is carried as it is, and an icon that breaks its rule is refused
//! when the image is planned, at its key, in the rule's words.

use std::path::{Path, PathBuf};
use std::process::Output;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

const SVG: &str =
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle r="6"/></svg>"##;

/// An add-on product of one component whose members are `members`, with
/// `icon.svg` holding `icon`.
fn project(dir: &Path, members: &str, icon: &str) {
    write(
        &dir.join("boards/generic-test/board.toml"),
        &std::fs::read_to_string(repo().join("examples/boards/generic-test/board.toml"))
            .expect("board"),
    );
    write(
        &dir.join("components/addon/component.toml"),
        &format!(
            "version = 1\nname = \"addon\"\ndescription = \"An add-on\"\n\n[sources.files]\npath = \"files\"\n\n[package]\nversion = \"1.0.0\"\narchitecture = \"x86_64\"\nmaintainer = \"Gaia Test <gaia-test@example.invalid>\"\nmembers = {members}\n\n[[install]]\nfrom = {{ source = \"files\", path = \"run\" }}\nto = \"/run\"\nmode = \"0755\"\n"
        ),
    );
    write(&dir.join("components/addon/files/run"), "#!/bin/sh\n");
    write(
        &dir.join("components/addon/addon.toml"),
        "name = \"addon\"\n",
    );
    write(&dir.join("components/addon/icon.svg"), icon);
    write(
        &dir.join("product.toml"),
        &format!(
            "version = 1\nname = \"addon\"\n\n[components]\naddon = \"components/addon/component.toml\"\n\n[[images]]\nname = \"addon\"\nboard = \"boards/generic-test/board.toml\"\ncomponents = [\"addon\"]\nrecipe = \"signed-archive\"\n\n[images.settings]\ndomain = \"test-addon\"\nsignature = \"addon.sig\"\nextension = \"addon\"\nkey_env = \"GAIA_TEST_NO_KEY\"\nkey_id = \"{}\"\ntrusted = \"{}\"\n",
            "ab".repeat(32),
            "cd".repeat(32)
        ),
    );
}

/// `gaia lock` (the one source is a directory here), then `gaia plan`:
/// the output of the first that fails, or of the plan.
fn plan(dir: &Path) -> Output {
    let lock = std::process::Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(["lock", "product.toml"])
        .current_dir(dir)
        .output()
        .expect("gaia runs");
    if !lock.status.success() {
        return lock;
    }
    let recipes = repo().join("recipes");
    std::process::Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(["plan", "product.toml", "--recipes"])
        .arg(&recipes)
        .current_dir(dir)
        .output()
        .expect("gaia runs")
}

#[test]
fn an_icon_member_is_carried_as_it_is_and_refused_when_it_breaks_its_rule() {
    let icon = r#"["addon.toml", { file = "icon.svg", icon = true }]"#;
    // A plain SVG plans; its `@setting:` text is not a token to expand.
    let dir = tempfile::tempdir().expect("tempdir");
    project(
        dir.path(),
        icon,
        &SVG.replace("<circle", "<desc>@setting:nothing@</desc><circle"),
    );
    let out = plan(dir.path());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // One that runs a script is refused at its key, in the rule's words.
    let dir = tempfile::tempdir().expect("tempdir");
    project(
        dir.path(),
        icon,
        &SVG.replace("</svg>", "<script>x()</script></svg>"),
    );
    let out = plan(dir.path());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        err.contains("package.members[1]")
            && err.contains("the icon icon.svg is refused: it holds a script"),
        "{err}"
    );

    // An icon's limits are the member's: a smaller one refuses it.
    let dir = tempfile::tempdir().expect("tempdir");
    project(
        dir.path(),
        r#"["addon.toml", { file = "icon.svg", icon = true, max_bytes = 16 }]"#,
        SVG,
    );
    let err = String::from_utf8_lossy(&plan(dir.path()).stderr).to_string();
    assert!(err.contains("over the 16-byte limit"), "{err}");

    // Limits without `icon = true` say what they are for.
    let dir = tempfile::tempdir().expect("tempdir");
    project(
        dir.path(),
        r#"["addon.toml", { file = "icon.svg", max_side = 64 }]"#,
        SVG,
    );
    let err = String::from_utf8_lossy(&plan(dir.path()).stderr).to_string();
    assert!(
        err.contains("are an icon's limits: set `icon = true`"),
        "{err}"
    );
}
