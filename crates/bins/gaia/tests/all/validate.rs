//! `gaia validate`: description files checked on their own, with no lock,
//! no store and no tools. The examples pass; a bad file fails naming its key.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&src, &dst);
        } else {
            gaia_store::copy_file(&src, &dst).expect("copy");
        }
    }
}

/// The examples, copied so a test can change them.
fn examples() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    copy_dir(&repo().join("examples"), &dir.path().join("examples"));
    dir
}

/// Runs with an empty PATH and a store that does not exist: validate needs
/// neither.
fn validate(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .arg("validate")
        .args(args)
        .current_dir(dir)
        .env("PATH", "")
        .env("GAIA_STORE", dir.join("no-store"))
        .output()
        .expect("runs");
    println!("$ gaia validate {}", args.join(" "));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    out
}

fn edit(path: &Path, from: &str, to: &str) {
    let text = std::fs::read_to_string(path).expect("read");
    assert!(text.contains(from), "{} has no {from:?}", path.display());
    std::fs::write(path, text.replace(from, to)).expect("write");
}

const BOARD: &str = "examples/boards/zero-3e/board.toml";
const FAMILY: &str = "examples/boards/rk35xx/family.toml";
const COMPONENT: &str = "examples/components/usb-gadget-network/component.toml";
const PRODUCT: &str = "examples/products/zero-3e-demo/product.toml";

#[test]
fn each_kind_of_example_is_ok_and_named() {
    let dir = examples();
    let out = validate(dir.path(), &[BOARD, FAMILY, COMPONENT, PRODUCT]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        [
            format!("ok  board  {BOARD}"),
            format!("ok  family  {FAMILY}"),
            format!("ok  component  {COMPONENT}"),
            format!("ok  product  {PRODUCT}"),
        ]
    );
    assert!(!dir.path().join("no-store").exists(), "no store is made");
}

#[test]
fn an_unknown_key_fails_with_the_file_the_key_and_the_one_meant() {
    let dir = examples();
    edit(&dir.path().join(BOARD), "device_tree =", "device_tre =");
    let out = validate(dir.path(), &[BOARD]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(BOARD), "{err}");
    assert!(err.contains("kernel.device_tre"), "{err}");
    assert!(err.contains("did you mean `kernel.device_tree`?"), "{err}");
}

#[test]
fn a_source_that_is_not_named_fails_at_its_key() {
    let dir = examples();
    edit(
        &dir.path().join(BOARD),
        "source = \"rkbin\"",
        "source = \"rkbim\"",
    );
    let out = validate(dir.path(), &[BOARD]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no source named `rkbim`"), "{err}");
    assert!(err.contains("did you mean `rkbin`?"), "{err}");
}

#[test]
fn a_product_is_checked_with_the_files_it_names() {
    let dir = examples();
    // The product's board is bad: the product fails, naming the board file.
    edit(&dir.path().join(BOARD), "cpu = ", "cpus = ");
    let out = validate(dir.path(), &[PRODUCT]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(BOARD) && err.contains("target.cpus"), "{err}");
    // And a component the product does not have.
    let dir = examples();
    edit(
        &dir.path().join(PRODUCT),
        "components = [\"usb-gadget-network\"",
        "components = [\"usb-gadget\"",
    );
    let out = validate(dir.path(), &[PRODUCT]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("images[0].components[0]"), "{err}");
}

#[test]
fn it_stops_at_the_first_bad_file() {
    let dir = examples();
    edit(&dir.path().join(FAMILY), "[kernel]", "[kernal]");
    let out = validate(dir.path(), &[COMPONENT, FAMILY, PRODUCT]);
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text.lines().count(), 1, "one ok line, then the stop");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(FAMILY) && err.contains("kernal"), "{err}");
}

#[test]
fn a_family_that_extends_is_refused_and_kind_overrides_the_guess() {
    let dir = examples();
    // As a family, the board file is refused: it extends.
    let out = validate(dir.path(), &["--kind", "family", BOARD]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("a family file extends nothing"), "{err}");
    // As a board, the family has no name.
    let out = validate(dir.path(), &["--kind", "board", FAMILY]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("name") && err.contains("missing"), "{err}");
}

#[test]
fn no_file_a_missing_file_and_a_bad_kind_are_errors() {
    let dir = examples();
    assert_eq!(validate(dir.path(), &[]).status.code(), Some(2));
    let out = validate(dir.path(), &["examples/nothing.toml"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot read"));
    let out = validate(dir.path(), &["--kind", "image", BOARD]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--kind takes"));
}

/// Every recipe of Gaia's is told by its `stages` and read as a recipe.
#[test]
fn each_of_gaias_recipes_is_ok_and_named_a_recipe() {
    let dir = tempfile::tempdir().expect("tempdir");
    recipes(dir.path());
    let mut files: Vec<String> = std::fs::read_dir(dir.path().join("recipes"))
        .expect("recipes")
        .map(|entry| {
            format!(
                "recipes/{}",
                entry.expect("entry").file_name().to_string_lossy()
            )
        })
        .filter(|name| name.ends_with(".toml"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    let args: Vec<&str> = files.iter().map(String::as_str).collect();
    let out = validate(dir.path(), &args);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let want: Vec<String> = files.iter().map(|f| format!("ok  recipe  {f}")).collect();
    assert_eq!(text.lines().collect::<Vec<_>>(), want);
}

/// A recipe with a key a recipe does not have is refused in a recipe's
/// words: the recipe named, and the keys a recipe has. (It was read as a
/// component, and refused with a component's keys.)
#[test]
fn a_recipe_with_an_unknown_key_is_refused_as_a_recipe() {
    let dir = tempfile::tempdir().expect("tempdir");
    recipes(dir.path());
    edit(
        &dir.path().join("recipes/firmware.toml"),
        "[[connects]]",
        "[[connect]]",
    );
    let out = validate(dir.path(), &["recipes/firmware.toml"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        err.trim_end(),
        "gaia: recipes/firmware.toml:11: recipe firmware: connect: unknown key; \
         did you mean `connects`?"
    );
}

/// `--kind recipe` reads a file as a recipe whatever its keys.
#[test]
fn kind_recipe_reads_any_file_as_a_recipe() {
    let dir = examples();
    let out = validate(dir.path(), &["--kind", "recipe", COMPONENT]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!(
            "gaia: {COMPONENT}:15: recipe usb-gadget-network: install: unknown key; \
             the keys here are version, name, description, stages, connects, inputs, \
             outputs, parameters, consts"
        )),
        "{err}"
    );
}

/// The repository's recipes, copied into the temp dir as `recipes/`.
fn recipes(dir: &Path) {
    copy_dir(&repo().join("recipes"), &dir.join("recipes"));
}

const RECIPE: &str = "recipe = \"sd-image\"";

#[test]
fn a_product_whose_recipes_exist_passes_with_the_recipes_dir() {
    let dir = examples();
    recipes(dir.path());
    let out = validate(dir.path(), &["--recipes", "recipes", PRODUCT]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .collect::<Vec<_>>(),
        [format!("ok  product  {PRODUCT}")]
    );
}

#[test]
fn a_recipe_name_that_is_close_is_refused_with_the_one_meant() {
    let dir = examples();
    recipes(dir.path());
    edit(&dir.path().join(PRODUCT), RECIPE, "recipe = \"sd-imag\"");
    let out = validate(dir.path(), &["--recipes", "recipes", PRODUCT]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(PRODUCT), "{err}");
    assert!(err.contains("images[0].recipe"), "{err}");
    assert!(err.contains("no recipe named `sd-imag`"), "{err}");
    assert!(err.contains("did you mean `sd-image`?"), "{err}");
}

#[test]
fn a_recipe_name_far_from_any_lists_the_recipes_there_are() {
    let dir = examples();
    recipes(dir.path());
    edit(
        &dir.path().join(PRODUCT),
        RECIPE,
        "recipe = \"zzzzzzzzzzzz\"",
    );
    let out = validate(dir.path(), &["--recipes", "recipes", PRODUCT]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(PRODUCT), "{err}");
    assert!(err.contains("images[0].recipe"), "{err}");
    assert!(err.contains("no recipe named `zzzzzzzzzzzz`"), "{err}");
    assert!(!err.contains("did you mean"), "{err}");
    assert!(err.contains("the recipes are "), "{err}");
    for name in ["data-ext4", "firmware", "sd-image", "slot"] {
        assert!(err.contains(name), "{err}");
    }
}

#[test]
fn without_a_recipes_dir_the_recipe_check_is_skipped() {
    let dir = examples();
    edit(&dir.path().join(PRODUCT), RECIPE, "recipe = \"sd-imag\"");
    let out = validate(dir.path(), &[PRODUCT]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .collect::<Vec<_>>(),
        [format!("ok  product  {PRODUCT}")]
    );
}

#[test]
fn a_recipes_dir_that_does_not_exist_is_an_error_when_given() {
    let dir = examples();
    let out = validate(dir.path(), &["--recipes", "no-such-dir", PRODUCT]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no-such-dir"), "{err}");
}

const SETTINGS: &str = "[images.settings]\nid = \"zero-3e-demo\"\n";

#[test]
fn an_image_setting_the_recipe_does_not_declare_is_refused_by_name() {
    let dir = examples();
    recipes(dir.path());
    edit(
        &dir.path().join(PRODUCT),
        SETTINGS,
        &format!("{SETTINGS}journl = false\n"),
    );
    let out = validate(dir.path(), &["--recipes", "recipes", PRODUCT]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!(
            "{PRODUCT}: images[0].settings.journl: recipe sd-image: not a parameter of this recipe; did you mean journal?"
        )),
        "{err}"
    );
}

#[test]
fn an_image_setting_of_the_wrong_type_is_refused_by_name() {
    let dir = examples();
    recipes(dir.path());
    edit(
        &dir.path().join(PRODUCT),
        SETTINGS,
        &format!("{SETTINGS}journal = \"yes\"\n"),
    );
    let out = validate(dir.path(), &["--recipes", "recipes", PRODUCT]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!(
            "{PRODUCT}: images[0].settings.journal: recipe sd-image: wants a bool, got the string \"yes\""
        )),
        "{err}"
    );
}

/// A parameter with no default may be left for `--setting` at plan or
/// build.
#[test]
fn a_parameter_left_unset_is_not_refused() {
    let dir = examples();
    recipes(dir.path());
    edit(&dir.path().join(PRODUCT), SETTINGS, "[images.settings]\n");
    let out = validate(dir.path(), &["--recipes", "recipes", PRODUCT]);
    assert!(out.status.success());
}

const GENERATOR: &str = "examples/components/hello-rust/component.toml";

/// A `[generate.data]` block with `extra` added to its table.
fn generator_block(args: &str, extra: &str) -> String {
    format!(
        "\n[generate]\ntool = {{ source = \"src\", package = \"hello-rust\" }}\ndescription = \"daemon\"\nargs = [\"tree\", \"@description@\", \"@out@\"]\noutputs = [\"overlay.dts\"]\n\n[generate.data]\nargs = [{args}]\n{extra}"
    )
}

#[test]
fn a_generators_keys_file_must_exist_and_be_named() {
    let dir = examples();
    let file = dir.path().join(GENERATOR);
    let original = std::fs::read_to_string(&file).expect("read");
    let files = file.parent().expect("dir").join("files");
    std::fs::create_dir_all(&files).expect("mkdir");
    std::fs::write(files.join("slot-keys"), "abcd bench\n").expect("write");
    let with_keys = "\"data-partition\", \"--keys\", \"@keys@\", \"--out\", \"@out@\"";
    let without = "\"data-partition\", \"--out\", \"@out@\"";
    for (args, extra, why) in [
        (with_keys, "keys = \"files/slot-keys\"\n", None),
        (
            with_keys,
            "keys = \"files/none\"\n",
            Some("generate.data.keys"),
        ),
        (
            with_keys,
            "",
            Some("a run names @keys@, and no `keys` file is given"),
        ),
        (
            without,
            "keys = \"files/slot-keys\"\n",
            Some("a keys file is given, and no run names @keys@"),
        ),
    ] {
        std::fs::write(&file, format!("{original}{}", generator_block(args, extra)))
            .expect("write");
        let out = validate(dir.path(), &[GENERATOR]);
        let err = String::from_utf8_lossy(&out.stderr);
        match why {
            None => assert!(out.status.success(), "{err}"),
            Some(why) => {
                assert_eq!(out.status.code(), Some(2), "{extra}");
                assert!(err.contains(why), "{err}");
            }
        }
    }
}

#[test]
fn a_generators_tools_are_mapped_and_named() {
    let dir = examples();
    let file = dir.path().join(GENERATOR);
    let original = std::fs::read_to_string(&file).expect("read");
    let with_tool = "\"data-partition\", \"--merge\", \"@tool:dtmerge@\", \"--out\", \"@out@\"";
    let without = "\"data-partition\", \"--out\", \"@out@\"";
    for (args, extra, why) in [
        (
            with_tool,
            "tools = { dtmerge = \"rpi-dtmerge:bin/dtmerge\" }\n",
            None,
        ),
        (
            with_tool,
            "",
            Some("a run names @tool:dtmerge@, and `tools` maps no `dtmerge`"),
        ),
        (
            without,
            "tools = { dtmerge = \"rpi-dtmerge:bin/dtmerge\" }\n",
            Some("generate.data.tools.dtmerge: no run names @tool:dtmerge@"),
        ),
        (
            with_tool,
            "tools = { dtmerge = \"bin/dtmerge\" }\n",
            Some("is not `component:path`"),
        ),
        (
            with_tool,
            "tools = { dtmerge = \"rpi-dtmerge:../dtmerge\" }\n",
            Some("is not `component:path`"),
        ),
        (
            with_tool,
            "tools = { dtmerge = \"rpi-dtmerge:/bin/dtmerge\" }\n",
            Some("is not `component:path`"),
        ),
        (
            "\"data-partition\", \"@tool:Dt@\", \"@out@\"",
            "tools = { Dt = \"rpi-dtmerge:bin/dtmerge\" }\n",
            Some("`Dt` is not a tool's name"),
        ),
    ] {
        std::fs::write(&file, format!("{original}{}", generator_block(args, extra)))
            .expect("write");
        let out = validate(dir.path(), &[GENERATOR]);
        let err = String::from_utf8_lossy(&out.stderr);
        match why {
            None => assert!(out.status.success(), "{err}"),
            Some(why) => {
                assert_eq!(out.status.code(), Some(2), "{extra}");
                assert!(err.contains(why), "{err}");
            }
        }
    }
}
