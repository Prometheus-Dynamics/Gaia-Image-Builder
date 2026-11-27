//! Every recipe in the repository's `recipes/` plans for the generic test
//! board, so a broken recipe fails the gate, not a board build.
//!
//! Each recipe gets its own product: one image, the test board, the test
//! component, and every parameter it has no default for given a value of
//! its type. Nothing is fetched or built.

use gaia_recipe::{ParamType, Recipes};
use std::path::{Path, PathBuf};
use std::process::Command;

const URL: &str = "https://github.com/vasilakisfil/hello.service";
const COMMIT: &str = "3b9ee52ca0dbddcb64eb835e847f2059a8008ac5";
const IMAGE: &str = "docker.io/library/debian:trixie-slim";
const IMAGE_DIGEST: &str =
    "sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2";

/// The lock entries of test-tree's toolchain (Rust 1.99.0, for its
/// x86_64 musl target): each release file, with a digest of its own.
fn toolchain_lock() -> String {
    gaia_describe::rust_pieces("1.99.0", &["x86_64-unknown-linux-musl".to_string()])
        .into_iter()
        .enumerate()
        .map(|(n, piece)| {
            format!(
                "[source.\"test-tree.toolchain.{}\"]\nkind = \"download\"\nurl = \"{}\"\ndigest = \"sha256:{:064x}\"\n",
                piece.suffix,
                piece.url,
                n + 1
            )
        })
        .collect()
}

/// The tools the recipes' stages name, pinned to paths that need not exist:
/// planning never runs them.
const TOOLS: &[(&str, &str)] = &[
    ("mkfs_erofs", "/opt/tools/mkfs.erofs"),
    ("mke2fs", "/opt/tools/mke2fs"),
    ("debugfs", "/opt/tools/debugfs"),
    ("git", "/usr/bin/git"),
    ("curl", "/usr/bin/curl"),
    ("bwrap", "/usr/bin/bwrap"),
    ("espflash", "/opt/tools/espflash"),
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("the repository root")
}

/// A TOML value of `kind` for a parameter with no default.
fn value(kind: ParamType) -> &'static str {
    match kind {
        ParamType::Bool => "false",
        ParamType::Int => "1",
        ParamType::Float => "1.0",
        ParamType::String => "\"test\"",
        ParamType::Strings => "[]",
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
    gaia_store::copy_file(from, to).expect("copy");
}

/// The product for `recipe`, under `dir`, with its one image.
fn product(dir: &Path, examples: &Path, name: &str, recipe: &gaia_recipe::Recipe) {
    copy(
        &examples.join("boards/generic-test/board.toml"),
        &dir.join("boards/generic-test/board.toml"),
    );
    copy(
        &examples.join("components/test-tree/component.toml"),
        &dir.join("components/test-tree/component.toml"),
    );
    std::fs::write(
        dir.join("gaia.lock"),
        format!(
            "version = 1\n\n[source.\"test-tree.src\"]\nkind = \"git\"\nurl = \"{URL}\"\nref = \"master\"\ncommit = \"{COMMIT}\"\n[source.\"test-tree.root\"]\nkind = \"image\"\nreference = \"{IMAGE}\"\ndigest = \"{IMAGE_DIGEST}\"\n{}",
            toolchain_lock()
        ),
    )
    .expect("lock");
    // A recipe that takes `source` (and not `build`) takes a component with
    // one source and no `[build]`.
    let source_only = recipe.inputs.contains_key("source")
        && !recipe.inputs.contains_key("build")
        && !recipe.inputs.contains_key("system");
    if source_only {
        std::fs::create_dir_all(dir.join("components/test-source/files")).expect("mkdir");
        std::fs::write(dir.join("components/test-source/files/app"), b"elf").expect("write");
        std::fs::write(
            dir.join("components/test-source/component.toml"),
            "version = 1\nname = \"test-source\"\n[sources.files]\npath = \"files\"\n",
        )
        .expect("component");
    }
    // A recipe that takes `data` gets the test component as its data too.
    let data = if recipe.inputs.contains_key("data") {
        "data = [\"test-tree\"]\n"
    } else {
        ""
    };
    // And it is in `components` only for a recipe that takes components:
    // what an image names and its recipe does not take is refused.
    let components = if source_only {
        "components = [\"test-source\"]\n"
    } else if ["build", "system"]
        .iter()
        .any(|input| recipe.inputs.contains_key(*input))
    {
        "components = [\"test-tree\"]\n"
    } else {
        ""
    };
    let component_table = if source_only {
        "test-source = \"components/test-source/component.toml\"\n"
    } else {
        "test-tree = \"components/test-tree/component.toml\"\n"
    };
    let mut settings = String::new();
    for (key, param) in &recipe.parameters {
        if param.default.is_none() {
            settings.push_str(&format!("{key} = {}\n", value(param.kind)));
        }
    }
    std::fs::write(
        dir.join("product.toml"),
        format!(
            "version = 1\nname = \"{name}\"\n[components]\n{component_table}\n[[images]]\nname = \"img\"\nboard = \"boards/generic-test/board.toml\"\n{components}{data}recipe = \"{name}\"\n\n[images.settings]\n{settings}"
        ),
    )
    .expect("product");
}

#[test]
fn every_recipe_plans_for_the_generic_test_board() {
    let repo = repo();
    let recipes_dir = repo.join("recipes");
    let examples = repo.join("examples");
    let recipes = Recipes::load_dir(&recipes_dir).expect("the recipes load");
    assert!(
        !recipes.by_name.is_empty(),
        "no recipes in {}",
        recipes_dir.display()
    );
    for (name, recipe) in &recipes.by_name {
        // A recipe that takes a generator's files needs a board with an OS,
        // a kernel's device tree and a component with a [generate]: the
        // generic board has none. It is planned by its own test, on the
        // example board (`a_recipe_takes_the_generators_files_by_role`).
        if recipe.inputs.contains_key("generated") {
            continue;
        }
        // One that takes the kernel build's device trees needs a board with
        // an OS that builds a kernel: planned on the example board
        // (`a_ramdisk_boot_takes_the_kernel_the_tree_and_the_named_device_trees`).
        if recipe.inputs.contains_key("device-trees") {
            continue;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        product(dir.path(), &examples, name, recipe);
        let mut args = vec![
            "plan".to_string(),
            "product.toml".to_string(),
            "--recipes".to_string(),
            recipes_dir.display().to_string(),
        ];
        for (tool, path) in TOOLS {
            args.push("--tool".into());
            args.push(format!("{tool}={path}"));
        }
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(&args)
            .current_dir(dir.path())
            .env("GAIA_STORE", dir.path().join("store"))
            .output()
            .expect("gaia runs");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "recipe {name} does not plan:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        for stage in recipe.stages.keys() {
            assert!(
                text.contains(&format!("img::{stage}")),
                "recipe {name}: no stage {stage} in the plan:\n{text}"
            );
        }
        assert!(text.contains("\nplan: "), "recipe {name}: no plan:\n{text}");
        assert!(!dir.path().join("store").exists(), "plan touched the store");
    }
}

#[test]
fn a_data_recipe_without_a_data_component_names_images_data() {
    let repo = repo();
    let recipes_dir = repo.join("recipes");
    let recipes = Recipes::load_dir(&recipes_dir).expect("the recipes load");
    let recipe = &recipes.by_name["data-ext4"];
    let dir = tempfile::tempdir().expect("tempdir");
    product(dir.path(), &repo.join("examples"), "data-ext4", recipe);
    let text = std::fs::read_to_string(dir.path().join("product.toml")).expect("product");
    std::fs::write(
        dir.path().join("product.toml"),
        text.replace("data = [\"test-tree\"]\n", ""),
    )
    .expect("product");
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(["plan", "product.toml", "--recipes"])
        .arg(&recipes_dir)
        .current_dir(dir.path())
        .env("GAIA_STORE", dir.path().join("store"))
        .output()
        .expect("gaia runs");
    let error = String::from_utf8_lossy(&out.stderr);
    println!("{error}");
    assert!(!out.status.success());
    assert!(
        error.contains("images[0].data")
            && error.contains("takes one built component as `data`; this image has 0"),
        "{error}"
    );
}

/// `slot-disk` is `slot-boot` and more: every stage, edge, input, output,
/// constant and setting of `slot-boot` is in it, the same, so a change to
/// the one that misses the other fails here.
#[test]
fn slot_disk_is_slot_boot_and_more() {
    let recipes = Recipes::load_dir(repo().join("recipes")).expect("the recipes load");
    let boot = &recipes.by_name["slot-boot"];
    let disk = &recipes.by_name["slot-disk"];
    for (stage, node) in &boot.stages {
        assert_eq!(disk.stages.get(stage), Some(node), "stage {stage}");
    }
    for connect in &boot.connects {
        assert!(disk.connects.contains(connect), "{connect:?}");
    }
    for (input, ports) in &boot.inputs {
        let have = disk.inputs.get(input).expect(input);
        for port in ports {
            assert!(have.contains(port), "input {input}: {port}");
        }
    }
    for (output, port) in &boot.outputs {
        assert_eq!(disk.outputs.get(output), Some(port), "output {output}");
    }
    for (port, value) in &boot.consts {
        assert_eq!(disk.consts.get(port), Some(value), "const {port}");
    }
    for (name, parameter) in &boot.parameters {
        let have = disk.parameters.get(name).expect(name);
        assert_eq!(have.kind, parameter.kind, "parameter {name}");
        assert_eq!(have.default, parameter.default, "parameter {name}");
        assert_eq!(have.description, parameter.description, "parameter {name}");
        for port in &parameter.sets {
            assert!(have.sets.contains(port), "parameter {name}: {port}");
        }
    }
}

/// `esp-flash-prebuilt` is `esp-flash` with `source` in place of `build`:
/// stages, outputs and parameters must stay identical.
#[test]
fn esp_flash_prebuilt_matches_esp_flash() {
    let recipes = Recipes::load_dir(repo().join("recipes")).expect("the recipes load");
    let built = &recipes.by_name["esp-flash"];
    let prebuilt = &recipes.by_name["esp-flash-prebuilt"];
    assert_eq!(built.stages, prebuilt.stages);
    assert_eq!(built.outputs, prebuilt.outputs);
    assert_eq!(built.consts, prebuilt.consts);
    assert_eq!(built.parameters.len(), prebuilt.parameters.len());
    for (name, param) in &built.parameters {
        let other = prebuilt.parameters.get(name).expect(name);
        assert_eq!(other.kind, param.kind, "parameter {name}");
        assert_eq!(other.default, param.default, "parameter {name}");
        assert_eq!(other.sets, param.sets, "parameter {name}");
    }
}

/// End-to-end `gaia build` using `esp-flash-prebuilt` and a stub `espflash`
/// produces byte-identical `.bin` artifacts across two fresh stores.
#[test]
fn esp_flash_prebuilt_builds_reproducibly_through_gaia_cli() {
    use std::os::unix::fs::PermissionsExt;

    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let stub = root.join("espflash");
    std::fs::write(
        &stub,
        "#!/bin/sh\nset -eu\nif [ \"${1:-}\" = \"--version\" ]; then\n  echo 'espflash 4.7.0'\n  exit 0\nfi\nout=\"\"\nelf=\"\"\nfor arg in \"$@\"; do elf=\"$out\"; out=\"$arg\"; done\nprintf 'MERGED:' > \"$out\"\ncat \"$elf\" >> \"$out\"\n",
    )
    .expect("stub");
    let mut perms = std::fs::metadata(&stub).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&stub, perms).expect("chmod");

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board");
    std::fs::create_dir_all(root.join("components/app/elf")).expect("mkdir");
    std::fs::write(root.join("components/app/elf/app"), b"DUMMY-ELF-BYTES").expect("elf");
    std::fs::write(
        root.join("components/app/component.toml"),
        "version = 1\nname = \"app\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("component");
    std::fs::write(
        root.join("product.toml"),
        "version = 1\nname = \"mcu-demo\"\n[components]\napp = \"components/app/component.toml\"\n\n[[images]]\nname = \"fw\"\nboard = \"boards/mcu/board.toml\"\ncomponents = [\"app\"]\nrecipe = \"esp-flash-prebuilt\"\n\n[images.settings]\nchip = \"esp32c5\"\nflash_size = \"4mb\"\nflash_mode = \"dio\"\nflash_freq = \"40mhz\"\nxtal_freq = \"48mhz\"\nskip_padding = true\nmax_bytes = 4194304\n",
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let build_in = |store: &Path| -> Vec<u8> {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
                "--tool",
                &format!("espflash={}", stub.display()),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .output()
            .expect("gaia build");
        assert!(
            out.status.success(),
            "gaia build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout
            .lines()
            .find(|l| l.starts_with("fw.image"))
            .unwrap_or_else(|| panic!("no fw.image line in stdout:\n{stdout}"));
        let path = line
            .split_whitespace()
            .nth(1)
            .expect("output path after port name");
        std::fs::read(path).expect("read output bin")
    };

    let bytes_a = build_in(&root.join("store-a"));
    let bytes_b = build_in(&root.join("store-b"));
    assert_eq!(bytes_a, b"MERGED:DUMMY-ELF-BYTES");
    assert_eq!(bytes_a, bytes_b);
}

/// A `no_std` RISC-V board stating `[target].triple` wires a Rust component
/// (with plain `linker`/`icf`/`strip` knobs and no component-level `triple`)
/// directly into `recipes/esp-flash.toml`.
#[test]
fn nostd_riscv_board_triple_and_link_knobs_plan_into_esp_flash() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let triple = "riscv32imac-unknown-none-elf";
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        format!(
            "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"{triple}\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n"
        ),
    )
    .expect("board");
    std::fs::create_dir_all(root.join("components/fw/src")).expect("mkdir");
    std::fs::write(
        root.join("components/fw/component.toml"),
        format!(
            "version = 1\nname = \"fw\"\n\n[sources.src]\npath = \"src\"\n\n[sources.root]\nimage = \"{IMAGE}\"\nplatform = \"host\"\n\n[sources.toolchain]\nrust = \"1.99.0\"\ntargets = [\"{triple}\"]\n\n[build]\nbuilder = \"rust\"\nsource = \"src\"\n[build.settings]\npackage = \"fw\"\nlinker = \"rust-lld\"\nicf = \"none\"\nstrip = \"none\"\nbuild_std = \"core,alloc\"\nignore_rust_version = true\n"
        ),
    )
    .expect("component");
    std::fs::write(
        root.join("product.toml"),
        "version = 1\nname = \"mcu-rust-demo\"\n[components]\nfw = \"components/fw/component.toml\"\n\n[[images]]\nname = \"fw\"\nboard = \"boards/mcu/board.toml\"\ncomponents = [\"fw\"]\nrecipe = \"esp-flash\"\n\n[images.settings]\nchip = \"esp32c5\"\nflash_size = \"4mb\"\nflash_mode = \"dio\"\nflash_freq = \"40mhz\"\nxtal_freq = \"48mhz\"\nskip_padding = true\nmax_bytes = 4194304\n",
    )
    .expect("product");
    let lock_toolchain: String = gaia_describe::rust_pieces("1.99.0", &[triple.to_string()])
        .into_iter()
        .enumerate()
        .map(|(n, piece)| {
            format!(
                "[source.\"fw.toolchain.{}\"]\nkind = \"download\"\nurl = \"{}\"\ndigest = \"sha256:{:064x}\"\n",
                piece.suffix,
                piece.url,
                n + 1
            )
        })
        .collect();
    std::fs::write(
        root.join("gaia.lock"),
        format!(
            "version = 1\n\n[source.\"fw.root\"]\nkind = \"image\"\nreference = \"{IMAGE}\"\ndigest = \"{IMAGE_DIGEST}\"\n{lock_toolchain}"
        ),
    )
    .expect("lock");

    let mut args = vec![
        "plan".to_string(),
        "product.toml".to_string(),
        "--json".to_string(),
        "--recipes".to_string(),
        recipes_dir.display().to_string(),
    ];
    for (tool, path) in TOOLS {
        args.push("--tool".into());
        args.push(format!("{tool}={path}"));
    }
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(&args)
        .current_dir(root)
        .env("GAIA_STORE", root.join("store"))
        .output()
        .expect("gaia plan");
    assert!(
        out.status.success(),
        "gaia plan failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc: serde_json::Value = serde_json::from_str(&stdout).expect("plan JSON");
    let nodes = doc["graph"]["graph"]["nodes"]
        .as_array()
        .expect("graph nodes");
    let rust = nodes
        .iter()
        .find(|n| n["id"] == "gaia.build.rust")
        .expect("gaia.build.rust node");
    assert_eq!(rust["consts"]["triple"]["value"], triple);
    assert_eq!(rust["consts"]["linker"]["value"], "rust-lld");
    assert_eq!(rust["consts"]["icf"]["value"], "none");
    assert_eq!(rust["consts"]["strip"]["value"], "none");
    assert_eq!(rust["consts"]["build_std"]["value"], "core,alloc");
    assert_eq!(rust["consts"]["ignore_rust_version"]["value"], true);
    assert!(
        nodes.iter().any(|n| n["id"] == "gaia.firmware.espflash"),
        "missing gaia.firmware.espflash node"
    );
    assert!(
        stdout.contains("rust-std-1.99.0-riscv32imac-unknown-none-elf"),
        "{stdout}"
    );
}
