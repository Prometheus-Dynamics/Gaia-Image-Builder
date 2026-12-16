//! Every recipe in the repository's `recipes/` plans for the generic test
//! board, so a broken recipe fails the gate, not a board build.
//!
//! Each recipe gets its own product: one image, the test board, the test
//! component, and every parameter it has no default for given a value of
//! its type. Nothing is fetched or built.

use gaia_recipe::{ParamType, Recipes};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) const URL: &str = "https://github.com/vasilakisfil/hello.service";
pub(crate) const COMMIT: &str = "3b9ee52ca0dbddcb64eb835e847f2059a8008ac5";
pub(crate) const IMAGE: &str = "docker.io/library/debian:trixie-slim";
pub(crate) const IMAGE_DIGEST: &str =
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
pub(crate) const TOOLS: &[(&str, &str)] = &[
    ("mkfs_erofs", "/opt/tools/mkfs.erofs"),
    ("mke2fs", "/opt/tools/mke2fs"),
    ("debugfs", "/opt/tools/debugfs"),
    ("git", "/usr/bin/git"),
    ("curl", "/usr/bin/curl"),
    ("bwrap", "/usr/bin/bwrap"),
    ("espflash", "/opt/tools/espflash"),
];

pub(crate) fn repo() -> PathBuf {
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
        ParamType::File => "{ file = \"test\" }",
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
    // A recipe that takes `control` (a package) takes a component with a
    // [package], its files placed by an [[install]] entry.
    let packaged = recipe.inputs.contains_key("control");
    if packaged {
        std::fs::create_dir_all(dir.join("components/test-package/files")).expect("mkdir");
        std::fs::write(
            dir.join("components/test-package/files/run"),
            b"#!/bin/sh\n",
        )
        .expect("write");
        std::fs::write(
            dir.join("components/test-package/component.toml"),
            "version = 1\nname = \"test-package\"\ndescription = \"A package\"\n[sources.files]\npath = \"files\"\n[package]\nversion = \"1.0.0\"\narchitecture = \"x86_64\"\nmaintainer = \"Gaia Test <gaia-test@example.invalid>\"\n[[install]]\nfrom = { source = \"files\", path = \"run\" }\nto = \"/run\"\nmode = \"0755\"\n",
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
    let components = if packaged {
        "components = [\"test-package\"]\n"
    } else if source_only {
        "components = [\"test-source\"]\n"
    } else if ["build", "system"]
        .iter()
        .any(|input| recipe.inputs.contains_key(*input))
    {
        "components = [\"test-tree\"]\n"
    } else {
        ""
    };
    let component_table = if packaged {
        "test-package = \"components/test-package/component.toml\"\n"
    } else if source_only {
        "test-source = \"components/test-source/component.toml\"\n"
    } else {
        "test-tree = \"components/test-tree/component.toml\"\n"
    };
    let mut settings = String::new();
    for (key, param) in &recipe.parameters {
        // A file is optional: unset, its ports are left unconnected.
        if param.default.is_none() && param.kind != ParamType::File {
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
        // A fleet aggregation recipe fans in outputs from prior images in a
        // multi-image product: planned and built end-to-end in `firmware_fleet.rs`.
        if recipe.inputs.keys().any(|k| k.starts_with("fleet.")) {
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

/// `rpi-ramdisk-boot-generated` is `rpi-ramdisk-boot` plus the generated board
/// overlay: every stage, input, output, constant and parameter of
/// `rpi-ramdisk-boot` stays in sync.
#[test]
fn rpi_ramdisk_boot_generated_is_rpi_ramdisk_boot_and_more() {
    let recipes = Recipes::load_dir(repo().join("recipes")).expect("the recipes load");
    let plain = &recipes.by_name["rpi-ramdisk-boot"];
    let generated = &recipes.by_name["rpi-ramdisk-boot-generated"];
    for (stage, node) in &plain.stages {
        assert_eq!(generated.stages.get(stage), Some(node), "stage {stage}");
    }
    for (input, ports) in &plain.inputs {
        let have = generated.inputs.get(input).expect(input);
        for port in ports {
            assert!(have.contains(port), "input {input}: {port}");
        }
    }
    for (output, port) in &plain.outputs {
        assert_eq!(generated.outputs.get(output), Some(port), "output {output}");
    }
    for (port, value) in &plain.consts {
        assert_eq!(generated.consts.get(port), Some(value), "const {port}");
    }
    for (name, parameter) in &plain.parameters {
        let have = generated.parameters.get(name).expect(name);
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

/// `mcu-firmware-prebuilt` is `mcu-firmware` with `source` in place of `build`:
/// stages, outputs and parameters must stay identical.
#[test]
fn mcu_firmware_prebuilt_matches_mcu_firmware() {
    let recipes = Recipes::load_dir(repo().join("recipes")).expect("the recipes load");
    let built = &recipes.by_name["mcu-firmware"];
    let prebuilt = &recipes.by_name["mcu-firmware-prebuilt"];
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

/// Writes a deterministic `espflash` stub that emits a valid 1-segment `0xE9`
/// Espressif image (with exact XOR checksum and appended SHA-256) so
/// `gaia.check.firmware-image` verifies it end-to-end.
fn write_valid_espflash_stub(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(
        path,
        r#"#!/usr/bin/env python3
import hashlib, struct, sys
if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("espflash 4.7.0")
    sys.exit(0)
chip, size = "", ""
pos = []
i = 2
while i < len(sys.argv):
    a = sys.argv[i]
    if a == "--chip":
        chip = sys.argv[i + 1]; i += 2
    elif a == "--flash-size":
        size = sys.argv[i + 1]; i += 2
    elif a in ("--flash-mode","--flash-freq","--xtal-freq","--min-chip-rev","--bootloader","--partition-table","--partition-table-offset"):
        i += 2
    elif a in ("--skip-update-check","--merge","--skip-padding","--ignore-app-descriptor"):
        i += 1
    else:
        pos.append(a); i += 1
elf_path, out_path = pos[0], pos[1]
payload = f"CHIP={chip} SIZE={size} ELF=".encode() + open(elf_path, "rb").read()
hdr = bytearray(24)
hdr[0] = 0xE9
hdr[1] = 1
hdr[2] = 0x02
hdr[3] = 0x20
struct.pack_into("<I", hdr, 4, 0x40800000)
hdr[23] = 1
seg = struct.pack("<II", 0x40800000, len(payload)) + payload
img = bytearray(hdr) + seg
chk = 0xEF
for b in payload:
    chk ^= b
pad = (15 - (len(img) % 16)) % 16
img.extend(b"\x00" * pad)
img.append(chk)
img.extend(hashlib.sha256(img).digest())
open(out_path, "wb").write(img)
"#,
    )
    .expect("stub");
    let mut perms = std::fs::metadata(path).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).expect("chmod");
}

/// End-to-end `gaia build` using `esp-flash-prebuilt` and a stub `espflash`
/// produces byte-identical `.bin` artifacts across two fresh stores.
#[test]
fn esp_flash_prebuilt_builds_reproducibly_through_gaia_cli() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let stub = root.join("espflash");
    write_valid_espflash_stub(&stub);

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board");
    std::fs::create_dir_all(root.join("components/app/elf")).expect("mkdir");
    let elf = minimal_elf32(243, 0x4080_0000, [0x13; 16]);
    std::fs::write(root.join("components/app/elf/app"), &elf).expect("elf");
    std::fs::write(
        root.join("components/app/component.toml"),
        "version = 1\nname = \"app\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("component");
    std::fs::write(
        root.join("product.toml"),
        "version = 1\nname = \"mcu-demo\"\n[components]\napp = \"components/app/component.toml\"\n\n[[images]]\nname = \"fw\"\nboard = \"boards/mcu/board.toml\"\ncomponents = [\"app\"]\nrecipe = \"esp-flash-prebuilt\"\n\n[images.settings]\nchip = \"esp32c5\"\ntarget_triple = \"riscv32imac-unknown-none-elf\"\nflash_size = \"4mb\"\nflash_mode = \"dio\"\nflash_freq = \"40mhz\"\nxtal_freq = \"48mhz\"\nskip_padding = true\nmax_bytes = 4194304\nmax_flash_bytes = 4096\nmax_ram_bytes = 4096\n",
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let build_in = |store: &Path| -> [Vec<u8>; 5] {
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
        let take = |port: &str| {
            let line = stdout
                .lines()
                .find(|l| l.split_whitespace().next() == Some(port))
                .unwrap_or_else(|| panic!("no {port} line in stdout:\n{stdout}"));
            let path = line
                .split_whitespace()
                .nth(1)
                .expect("output path after port name");
            std::fs::read(path).expect("read output")
        };
        [
            take("fw.image"),
            take("fw.image_verify"),
            take("fw.size_report"),
            take("fw.size_summary"),
            take("fw.manifest"),
        ]
    };

    let [img_a, ver_a, rep_a, sum_a, man_a] = build_in(&root.join("a/store"));
    let [img_b, ver_b, rep_b, sum_b, man_b] = build_in(&root.join("b/store"));
    assert_eq!(img_a[0], 0xE9);
    assert_eq!(img_a, img_b);
    assert_eq!(ver_a, ver_b);
    assert_eq!(rep_a, rep_b);
    assert_eq!(sum_a, sum_b);
    assert_eq!(man_a, man_b);
    let verify: serde_json::Value = serde_json::from_slice(&ver_a).expect("verify json");
    assert_eq!(verify["format"], "gaia.firmware-image-verify");
    assert_eq!(verify["verified"], true);
    assert_eq!(verify["esp_hash_verified"], true);
    let manifest: serde_json::Value = serde_json::from_slice(&man_a).expect("manifest json");
    assert_eq!(manifest["format"], "gaia.firmware-manifest");
    assert_eq!(manifest["target_triple"], "riscv32imac-unknown-none-elf");
    assert_eq!(manifest["chip"], "esp32c5");
    assert_eq!(manifest["elf"]["flash_bytes"], 16);
    assert_eq!(manifest["image"]["size_bytes"], img_a.len());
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

/// A `no_std` MCU Rust component (with `profile`, `features`, `build_std`,
/// `ignore_rust_version`, `linker`, `icf`, `strip`) plans cleanly into
/// `recipes/mcu-firmware.toml` (`gaia.build.rust` -> `gaia.size.elf` ->
/// `gaia.firmware.elf-image` with `uf2_family_id` -> `gaia.report.firmware`).
#[test]
fn mcu_firmware_plans_rust_build_into_elf_image_and_uf2() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let triple = "thumbv7em-none-eabihf";
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        format!(
            "version = 1\nname = \"mcu\"\n[target]\narch = \"arm\"\nos = \"none\"\ntriple = \"{triple}\"\n"
        ),
    )
    .expect("board");
    std::fs::create_dir_all(root.join("components/fw/src")).expect("mkdir");
    std::fs::write(
        root.join("components/fw/component.toml"),
        format!(
            "version = 1\nname = \"fw\"\n\n[sources.src]\npath = \"src\"\n\n[sources.root]\nimage = \"{IMAGE}\"\nplatform = \"host\"\n\n[sources.toolchain]\nrust = \"1.99.0\"\ntargets = [\"{triple}\"]\n\n[build]\nbuilder = \"rust\"\nsource = \"src\"\n[build.settings]\npackage = \"fw\"\nprofile = \"release\"\nfeatures = \"rt\"\nlinker = \"rust-lld\"\nicf = \"none\"\nstrip = \"none\"\nbuild_std = \"core,alloc\"\nignore_rust_version = true\n"
        ),
    )
    .expect("component");
    std::fs::write(
        root.join("product.toml"),
        format!(
            "version = 1\nname = \"mcu-uf2-demo\"\n[components]\nfw = \"components/fw/component.toml\"\n\n[[images]]\nname = \"fw\"\nboard = \"boards/mcu/board.toml\"\ncomponents = [\"fw\"]\nrecipe = \"mcu-firmware\"\n\n[images.settings]\nchip = \"cortex-m4\"\ntarget_triple = \"{triple}\"\nmax_flash_bytes = 262144\nmax_ram_bytes = 65536\nforbid_symbols = \"__adddf3,__muldf3,core::fmt::*\"\nuf2_family_id = 0xE48BFF56\n"
        ),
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
    assert_eq!(rust["consts"]["profile"]["value"], "release");
    assert_eq!(rust["consts"]["features"]["value"], "rt");
    assert_eq!(rust["consts"]["build_std"]["value"], "core,alloc");
    assert_eq!(rust["consts"]["ignore_rust_version"]["value"], true);

    let size = nodes
        .iter()
        .find(|n| n["id"] == "gaia.size.elf")
        .expect("gaia.size.elf node");
    assert_eq!(size["consts"]["target_triple"]["value"], triple);
    assert_eq!(size["consts"]["max_flash_bytes"]["value"], 262_144);
    assert_eq!(size["consts"]["max_ram_bytes"]["value"], 65_536);
    assert_eq!(
        size["consts"]["forbid_symbols"]["value"],
        "__adddf3,__muldf3,core::fmt::*"
    );

    let pack = nodes
        .iter()
        .find(|n| n["id"] == "gaia.firmware.elf-image")
        .expect("gaia.firmware.elf-image node");
    assert_eq!(pack["consts"]["uf2_family_id"]["value"], 0xE48B_FF56u64);

    let verify = nodes
        .iter()
        .find(|n| n["id"] == "gaia.check.firmware-image")
        .expect("gaia.check.firmware-image node");
    assert_eq!(verify["consts"]["format"]["value"], "uf2");
    assert_eq!(
        verify["consts"]["expected_uf2_family_id"]["value"],
        0xE48B_FF56u64
    );

    assert!(
        nodes.iter().any(|n| n["id"] == "gaia.report.firmware"),
        "missing gaia.report.firmware node"
    );
}

/// Minimal 32-bit little-endian ELF32 with one `PT_LOAD` segment and `.text`
/// section header at `vaddr` so real `espflash` emits a valid app segment.
fn minimal_elf32(e_machine: u16, vaddr: u32, code: [u8; 16]) -> Vec<u8> {
    let ehdr_size: u16 = 52;
    let phdr_size: u16 = 32;
    let code_off: u32 = u32::from(ehdr_size) + u32::from(phdr_size);
    let shstrtab: &[u8] = b"\0.text\0.shstrtab\0";
    let shstr_off: u32 = code_off + code.len() as u32;
    let shoff: u32 = shstr_off + shstrtab.len() as u32;
    let mut elf = Vec::with_capacity(shoff as usize + 3 * 40);
    elf.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    elf.extend_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf.extend_from_slice(&e_machine.to_le_bytes());
    elf.extend_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    elf.extend_from_slice(&vaddr.to_le_bytes());
    elf.extend_from_slice(&u32::from(ehdr_size).to_le_bytes());
    elf.extend_from_slice(&shoff.to_le_bytes());
    elf.extend_from_slice(&0u32.to_le_bytes());
    elf.extend_from_slice(&ehdr_size.to_le_bytes());
    elf.extend_from_slice(&phdr_size.to_le_bytes());
    elf.extend_from_slice(&1u16.to_le_bytes());
    elf.extend_from_slice(&40u16.to_le_bytes()); // e_shentsize
    elf.extend_from_slice(&3u16.to_le_bytes()); // e_shnum
    elf.extend_from_slice(&2u16.to_le_bytes()); // e_shstrndx
    // PT_LOAD (1), PF_R | PF_X (5)
    elf.extend_from_slice(&1u32.to_le_bytes());
    elf.extend_from_slice(&code_off.to_le_bytes());
    elf.extend_from_slice(&vaddr.to_le_bytes());
    elf.extend_from_slice(&vaddr.to_le_bytes());
    elf.extend_from_slice(&(code.len() as u32).to_le_bytes());
    elf.extend_from_slice(&(code.len() as u32).to_le_bytes());
    elf.extend_from_slice(&5u32.to_le_bytes());
    elf.extend_from_slice(&4u32.to_le_bytes());
    elf.extend_from_slice(&code);
    elf.extend_from_slice(shstrtab);
    let shdrs: [[u32; 10]; 3] = [
        [0; 10],
        [1, 1, 0x6, vaddr, code_off, code.len() as u32, 0, 0, 4, 0],
        [7, 3, 0, 0, shstr_off, shstrtab.len() as u32, 0, 0, 1, 0],
    ];
    for sh in shdrs {
        for word in sh {
            elf.extend_from_slice(&word.to_le_bytes());
        }
    }
    elf
}

/// One `product.toml` packages multiple `esp-flash-prebuilt` images (with
/// distinct architectures, chips, and per-image `flash_size` / `max_bytes`
/// caps) in a single `gaia build` invocation, reproducibly across fresh stores,
/// and enforces per-image size budgets independently.
#[test]
fn multi_image_product_packs_multiple_esp_flash_targets_with_per_image_caps() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let stub = root.join("espflash");
    write_valid_espflash_stub(&stub);

    std::fs::create_dir_all(root.join("boards/mcu-4mb")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu-4mb/board.toml"),
        "version = 1\nname = \"mcu-4mb\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"riscv32imac-unknown-none-elf\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board 4mb");
    std::fs::create_dir_all(root.join("boards/mcu-16mb")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu-16mb/board.toml"),
        "version = 1\nname = \"mcu-16mb\"\n[target]\narch = \"other32\"\nos = \"none\"\ntriple = \"xtensa-unknown-none-elf\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board 16mb");

    let elf_4mb = minimal_elf32(243, 0x4080_0000, [0x13; 16]);
    let elf_16mb = minimal_elf32(94, 0x4037_8000, [0x20; 16]);

    std::fs::create_dir_all(root.join("components/app-4mb/elf")).expect("mkdir");
    std::fs::write(root.join("components/app-4mb/elf/app"), &elf_4mb).expect("elf 4mb");
    std::fs::write(
        root.join("components/app-4mb/component.toml"),
        "version = 1\nname = \"app-4mb\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp 4mb");

    std::fs::create_dir_all(root.join("components/app-16mb/elf")).expect("mkdir");
    std::fs::write(root.join("components/app-16mb/elf/app"), &elf_16mb).expect("elf 16mb");
    std::fs::write(
        root.join("components/app-16mb/component.toml"),
        "version = 1\nname = \"app-16mb\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp 16mb");

    let product = |small_cap: u64, small_flash_cap: u64| {
        format!(
            r#"version = 1
name = "multi-mcu"

[components]
app_4mb = "components/app-4mb/component.toml"
app_16mb = "components/app-16mb/component.toml"

[[images]]
name = "mcu_small"
board = "boards/mcu-4mb/board.toml"
components = ["app_4mb"]
recipe = "esp-flash-prebuilt"

[images.settings]
chip = "esp32c5"
target_triple = "riscv32imac-unknown-none-elf"
flash_size = "4mb"
flash_mode = "dio"
flash_freq = "40mhz"
xtal_freq = "48mhz"
skip_padding = true
max_bytes = {small_cap}
max_flash_bytes = {small_flash_cap}

[[images]]
name = "mcu_large"
board = "boards/mcu-16mb/board.toml"
components = ["app_16mb"]
recipe = "esp-flash-prebuilt"

[images.settings]
chip = "esp32s3"
target_triple = "xtensa-unknown-none-elf"
flash_size = "16mb"
flash_mode = "qio"
flash_freq = "80mhz"
skip_padding = true
max_bytes = 16777216
max_flash_bytes = 4096
"#
        )
    };
    std::fs::write(root.join("product.toml"), product(4_194_304, 4096)).expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let build_in = |store: &Path| -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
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
        let take = |port: &str| {
            let line = stdout
                .lines()
                .find(|l| l.split_whitespace().next() == Some(port))
                .unwrap_or_else(|| panic!("missing {port} in stdout:\n{stdout}"));
            let path = line.split_whitespace().nth(1).expect("output path");
            std::fs::read(path).expect("read output")
        };
        (
            take("mcu_small.image"),
            take("mcu_large.image"),
            take("mcu_small.manifest"),
            take("mcu_large.manifest"),
        )
    };

    let (small_a, large_a, small_man_a, large_man_a) = build_in(&root.join("a/store"));
    let (small_b, large_b, small_man_b, large_man_b) = build_in(&root.join("b/store"));
    assert_eq!(small_a[0], 0xE9);
    assert_eq!(large_a[0], 0xE9);
    assert_ne!(small_a, large_a);
    assert_eq!(small_a, small_b);
    assert_eq!(large_a, large_b);
    assert_eq!(small_man_a, small_man_b);
    assert_eq!(large_man_a, large_man_b);

    // Lowering only mcu_small's max_bytes cap fails that image's pack step.
    std::fs::write(root.join("product.toml"), product(16, 4096)).expect("tight cap");
    let failed = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "build",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
            "--tool",
            &format!("espflash={}", stub.display()),
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("c/store"))
        .output()
        .expect("gaia build");
    assert!(!failed.status.success(), "tight max_bytes must fail");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains("over max_bytes"), "{stderr}");

    // Lowering only mcu_small's ELF max_flash_bytes fails gaia.size.elf.
    std::fs::write(root.join("product.toml"), product(4_194_304, 8)).expect("tight flash");
    let failed_elf = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "build",
            "product.toml",
            "--recipes",
            &recipes_dir.display().to_string(),
            "--tool",
            &format!("espflash={}", stub.display()),
        ])
        .current_dir(root)
        .env("GAIA_STORE", root.join("d/store"))
        .output()
        .expect("gaia build");
    assert!(
        !failed_elf.status.success(),
        "tight max_flash_bytes must fail"
    );
    let stderr = String::from_utf8_lossy(&failed_elf.stderr);
    assert!(stderr.contains("max_flash_bytes"), "{stderr}");
}

/// Real `espflash` (when installed on PATH) packs a 4 MiB RISC-V ELF and a
/// 16 MiB second-architecture ELF from one `product.toml` in a single
/// `gaia build` invocation, byte-reproducibly across two fresh stores.
#[test]
fn multi_image_product_packs_real_elf_fixtures_with_espflash() {
    let found = Command::new("sh")
        .args(["-c", "command -v espflash"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|p| !p.is_empty());
    if found.is_none() {
        eprintln!("SKIPPED: espflash not installed on PATH");
        return;
    }

    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let riscv_elf = minimal_elf32(
        243,
        0x4080_0000,
        [
            0x13, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00, 0x00, 0x13, 0x00,
            0x00, 0x00,
        ],
    );
    let second_elf = minimal_elf32(
        94,
        0x4037_8000,
        [
            0xf0, 0x20, 0x00, 0x00, 0xf0, 0x20, 0x00, 0x00, 0xf0, 0x20, 0x00, 0x00, 0xf0, 0x20,
            0x00, 0x00,
        ],
    );

    std::fs::create_dir_all(root.join("boards/mcu-4mb")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu-4mb/board.toml"),
        "version = 1\nname = \"mcu-4mb\"\n[target]\narch = \"riscv32\"\nos = \"none\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board 4mb");
    std::fs::create_dir_all(root.join("boards/mcu-16mb")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu-16mb/board.toml"),
        "version = 1\nname = \"mcu-16mb\"\n[target]\narch = \"other32\"\nos = \"none\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board 16mb");

    std::fs::create_dir_all(root.join("components/app-4mb/elf")).expect("mkdir");
    std::fs::write(root.join("components/app-4mb/elf/app"), &riscv_elf).expect("elf 4mb");
    std::fs::write(
        root.join("components/app-4mb/component.toml"),
        "version = 1\nname = \"app-4mb\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp 4mb");

    std::fs::create_dir_all(root.join("components/app-16mb/elf")).expect("mkdir");
    std::fs::write(root.join("components/app-16mb/elf/app"), &second_elf).expect("elf 16mb");
    std::fs::write(
        root.join("components/app-16mb/component.toml"),
        "version = 1\nname = \"app-16mb\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("comp 16mb");

    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "multi-mcu-real"

[components]
app_4mb = "components/app-4mb/component.toml"
app_16mb = "components/app-16mb/component.toml"

[[images]]
name = "mcu_4mb"
board = "boards/mcu-4mb/board.toml"
components = ["app_4mb"]
recipe = "esp-flash-prebuilt"

[images.settings]
chip = "esp32c5"
flash_size = "4mb"
flash_mode = "dio"
flash_freq = "40mhz"
xtal_freq = "48mhz"
skip_padding = true
ignore_app_descriptor = true
max_bytes = 4194304

[[images]]
name = "mcu_16mb"
board = "boards/mcu-16mb/board.toml"
components = ["app_16mb"]
recipe = "esp-flash-prebuilt"

[images.settings]
chip = "esp32s3"
flash_size = "16mb"
flash_mode = "dio"
flash_freq = "80mhz"
skip_padding = true
ignore_app_descriptor = true
max_bytes = 16777216
"#,
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let build_in = |store: &Path| -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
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
        let take = |port: &str| {
            let line = stdout
                .lines()
                .find(|l| l.split_whitespace().next() == Some(port))
                .unwrap_or_else(|| panic!("missing {port} in stdout:\n{stdout}"));
            let path = line.split_whitespace().nth(1).expect("output path");
            std::fs::read(path).expect("read output")
        };
        (
            take("mcu_4mb.image"),
            take("mcu_16mb.image"),
            take("mcu_4mb.manifest"),
            take("mcu_16mb.manifest"),
        )
    };

    let (img_4mb_a, img_16mb_a, man_4mb_a, man_16mb_a) = build_in(&root.join("a/store"));
    let (img_4mb_b, img_16mb_b, man_4mb_b, man_16mb_b) = build_in(&root.join("b/store"));
    assert!(img_4mb_a.len() > 1024 && img_4mb_a.len() <= 4_194_304);
    assert!(img_16mb_a.len() > 1024 && img_16mb_a.len() <= 16_777_216);
    assert_ne!(img_4mb_a, img_16mb_a);
    assert_eq!(img_4mb_a, img_4mb_b);
    assert_eq!(img_16mb_a, img_16mb_b);
    assert_eq!(man_4mb_a, man_4mb_b);
    assert_eq!(man_16mb_a, man_16mb_b);
    let m4: serde_json::Value = serde_json::from_slice(&man_4mb_a).expect("4mb manifest");
    let m16: serde_json::Value = serde_json::from_slice(&man_16mb_a).expect("16mb manifest");
    assert_eq!(m4["chip"], "esp32c5");
    assert_eq!(m4["image"]["size_bytes"], img_4mb_a.len());
    assert_eq!(m16["chip"], "esp32s3");
    assert_eq!(m16["image"]["size_bytes"], img_16mb_a.len());
}

/// The partition table entries (name, type, subtype, offset, size) in the
/// binary table at the start of `table`, up to its end marker.
fn table_entries(table: &[u8]) -> Vec<(String, u8, u8, u32, u32)> {
    table
        .as_chunks::<32>()
        .0
        .iter()
        .take_while(|entry| entry[..2] == [0xaa, 0x50])
        .map(|entry| {
            let word = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().expect("4"));
            let name = String::from_utf8_lossy(&entry[12..28])
                .trim_end_matches('\0')
                .to_string();
            (name, entry[2], entry[3], word(4), word(8))
        })
        .collect()
}

/// A partition table from a source of the product, by
/// `partition_table_file` (`{ source, path }`): real espflash
/// writes that table at 0x8000 of the merged image, and a changed table is
/// a changed step key and image. `gaia validate` refuses a file the source
/// does not have and a path that leaves it.
#[test]
fn a_partition_table_from_a_source_is_the_merged_images_table() {
    let found = Command::new("sh")
        .args(["-c", "command -v espflash"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|p| !p.is_empty());
    if found.is_none() {
        eprintln!("SKIPPED: espflash not installed on PATH");
        return;
    }
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let elf = minimal_elf32(
        243,
        0x4080_0000,
        [
            0x13, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00, 0x00, 0x13, 0x00,
            0x00, 0x00,
        ],
    );
    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board");
    std::fs::create_dir_all(root.join("components/app/elf")).expect("mkdir");
    std::fs::create_dir_all(root.join("boards")).expect("mkdir");
    std::fs::write(root.join("components/app/elf/app"), &elf).expect("elf");
    std::fs::write(
        root.join("components/app/component.toml"),
        "version = 1\nname = \"app\"\n[sources.elf]\npath = \"elf\"\n",
    )
    .expect("component");
    let csv = root.join("boards/partitions-ab.csv");
    let write_csv = |slot: u32| {
        std::fs::write(
            &csv,
            format!(
                "# Name, Type, SubType, Offset, Size, Flags\nnvs, data, nvs, 0x9000, 0x6000,\notadata, data, ota, 0xf000, 0x2000,\nota_0, app, ota_0, 0x20000, {slot:#x},\nota_1, app, ota_1, {:#x}, {slot:#x},\n",
                0x20000 + slot
            ),
        )
        .expect("csv")
    };
    write_csv(0x100000);
    let product = |file: &str| {
        std::fs::write(
            root.join("product.toml"),
            format!(
                "version = 1\nname = \"ab\"\n[sources.boards]\npath = \"boards\"\n[components]\napp = \"components/app/component.toml\"\n[[images]]\nname = \"mcu\"\nboard = \"boards/mcu/board.toml\"\ncomponents = [\"app\"]\nrecipe = \"esp-flash-prebuilt\"\n[images.settings]\nchip = \"esp32c5\"\nflash_size = \"4mb\"\nskip_padding = true\nignore_app_descriptor = true\nmax_bytes = 4194304\nelf = \"app\"\npartition_table_file = {file}\n"
            ),
        )
        .expect("product")
    };
    product("{ source = \"boards\", path = \"partitions-ab.csv\" }");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");
    let gaia = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(args)
            .args(["--recipes", &recipes_dir.display().to_string()])
            .current_dir(root)
            .env("GAIA_STORE", root.join("store"))
            .output()
            .expect("gaia")
    };
    let ok = gaia(&["validate", "product.toml"]);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let build = || -> (Vec<u8>, String) {
        let out = gaia(&["build", "product.toml"]);
        assert!(
            out.status.success(),
            "gaia build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout
            .lines()
            .find(|l| l.split_whitespace().next() == Some("mcu.image"))
            .unwrap_or_else(|| panic!("no mcu.image in:\n{stdout}"));
        let path = line.split_whitespace().nth(1).expect("a path");
        let shown = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(["show", "mcu.image"])
            .current_dir(root)
            .env("GAIA_STORE", root.join("store"))
            .output()
            .expect("gaia show");
        let key = String::from_utf8_lossy(&shown.stdout)
            .lines()
            .find_map(|l| l.split_once(", key ").map(|(_, key)| key.to_string()))
            .expect("a key");
        (std::fs::read(path).expect("image"), key)
    };
    let (first, first_key) = build();
    let want = |slot: u32| {
        vec![
            ("nvs".to_string(), 1, 2, 0x9000, 0x6000),
            ("otadata".to_string(), 1, 0, 0xf000, 0x2000),
            ("ota_0".to_string(), 0, 0x10, 0x20000, slot),
            ("ota_1".to_string(), 0, 0x11, 0x20000 + slot, slot),
        ]
    };
    assert_eq!(table_entries(&first[0x8000..0x9000]), want(0x100000));

    write_csv(0xe0000);
    let (second, second_key) = build();
    assert_eq!(table_entries(&second[0x8000..0x9000]), want(0xe0000));
    assert_ne!(first_key, second_key, "a changed table kept the key");

    for (file, says) in [
        (
            "{ source = \"boards\", path = \"missing.csv\" }",
            "images[0].settings.partition_table_file.path: the source boards",
        ),
        (
            "{ source = \"boards\", path = \"../components/app/elf/app\" }",
            "`../components/app/elf/app` leaves the place it is in",
        ),
        (
            "{ source = \"app.nope\", path = \"partitions-ab.csv\" }",
            "app has no source `nope`; its sources are elf",
        ),
        (
            "{ source = \"nope\", path = \"partitions-ab.csv\" }",
            "no source `nope`: name one of the product's, or `<component>.<source>` of a component of the image mcu; they are boards, app.elf",
        ),
    ] {
        product(file);
        let out = gaia(&["validate", "product.toml"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{file} was not refused");
        assert!(err.contains(says), "{file}: {err}");
    }
}

/// `esp-flash-ota-prebuilt` is `esp-flash-prebuilt` and more: every stage,
/// edge, input, output, constant and setting of `esp-flash-prebuilt` is in
/// it, so a change to the one that misses the other fails here. Only
/// `target_triple` differs: the OTA manifest records it, so it has no default.
#[test]
fn esp_flash_ota_prebuilt_is_esp_flash_prebuilt_and_more() {
    let recipes = Recipes::load_dir(repo().join("recipes")).expect("the recipes load");
    let plain = &recipes.by_name["esp-flash-prebuilt"];
    let ota = &recipes.by_name["esp-flash-ota-prebuilt"];
    for (stage, node) in &plain.stages {
        assert_eq!(ota.stages.get(stage), Some(node), "stage {stage}");
    }
    for connect in &plain.connects {
        assert!(ota.connects.contains(connect), "{connect:?}");
    }
    for (input, ports) in &plain.inputs {
        let have = ota.inputs.get(input).expect(input);
        for port in ports {
            assert!(have.contains(port), "input {input}: {port}");
        }
    }
    for (output, port) in &plain.outputs {
        assert_eq!(ota.outputs.get(output), Some(port), "output {output}");
    }
    for (port, value) in &plain.consts {
        assert_eq!(ota.consts.get(port), Some(value), "const {port}");
    }
    for (name, parameter) in &plain.parameters {
        let have = ota.parameters.get(name).expect(name);
        assert_eq!(have.kind, parameter.kind, "parameter {name}");
        if name != "target_triple" {
            assert_eq!(have.default, parameter.default, "parameter {name}");
        }
        for port in &parameter.sets {
            assert!(have.sets.contains(port), "parameter {name}: {port}");
        }
    }
    assert!(ota.parameters["target_triple"].default.is_none());
    for output in ["ota_bundle", "ota_manifest", "ota_verify"] {
        assert!(ota.outputs.contains_key(output), "output {output}");
    }
}

/// The path `gaia build` printed for `port`.
fn printed_path(stdout: &str, port: &str) -> PathBuf {
    let line = stdout
        .lines()
        .find(|l| l.split_whitespace().next() == Some(port))
        .unwrap_or_else(|| panic!("no {port} line in stdout:\n{stdout}"));
    PathBuf::from(
        line.split_whitespace()
            .nth(1)
            .expect("a path after the port"),
    )
}

/// Two boards built with `esp-flash-ota-prebuilt` and gathered by
/// `firmware-fleet`: each board gets its merged image and a verified OTA
/// bundle of that image, the fleet gets a flash manifest carrying the
/// product's `flash_hints`, and two fresh stores make the same bytes.
#[test]
fn esp_flash_ota_prebuilt_feeds_a_fleet_with_a_flash_manifest() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let stub = root.join("espflash");
    write_valid_espflash_stub(&stub);

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    )
    .expect("board");
    for (component, fill) in [("app-a", 0x13u8), ("app-b", 0x37u8)] {
        std::fs::create_dir_all(root.join(format!("components/{component}/elf"))).expect("mkdir");
        std::fs::write(
            root.join(format!("components/{component}/elf/app")),
            minimal_elf32(243, 0x4080_0000, [fill; 16]),
        )
        .expect("elf");
        std::fs::write(
            root.join(format!("components/{component}/component.toml")),
            format!("version = 1\nname = \"{component}\"\n[sources.elf]\npath = \"elf\"\n"),
        )
        .expect("component");
    }
    std::fs::write(
        root.join("product.toml"),
        r#"version = 1
name = "ota-fleet"

[components]
app-a = "components/app-a/component.toml"
app-b = "components/app-b/component.toml"

[[images]]
name = "node_a"
board = "boards/mcu/board.toml"
components = ["app-a"]
recipe = "esp-flash-ota-prebuilt"

[images.settings]
board = "node-a"
chip = "esp32c5"
target_triple = "riscv32imac-unknown-none-elf"
firmware_version = "0.1.0"
chunk_size = 64
flash_size = "4mb"
max_bytes = 4194304

[[images]]
name = "node_b"
board = "boards/mcu/board.toml"
components = ["app-b"]
recipe = "esp-flash-ota-prebuilt"

[images.settings]
board = "node-b"
chip = "esp32c5"
target_triple = "riscv32imac-unknown-none-elf"
firmware_version = "0.1.0"
chunk_size = 64
flash_size = "4mb"
max_bytes = 4194304

[[images]]
name = "fleet"
board = "boards/mcu/board.toml"
recipe = "firmware-fleet"

[images.settings]
flash_hints = '''
{
  "*": { "usb_match": [{ "vid": "0x303a", "pid": "0x1001" }] },
  "node_b": { "baud": 460800 }
}
'''
"#,
    )
    .expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let build_in = |store: &Path| -> String {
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
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let a = build_in(&root.join("a/store"));
    let b = build_in(&root.join("b/store"));
    let read = |stdout: &str, port: &str| std::fs::read(printed_path(stdout, port)).expect(port);

    // Each board: the merged image, and an OTA bundle of exactly that image.
    for (image, board) in [("node_a", "node-a"), ("node_b", "node-b")] {
        let merged = read(&a, &format!("{image}.image"));
        assert_eq!(merged[0], 0xE9);
        assert_eq!(merged, read(&b, &format!("{image}.image")));
        let manifest_bytes = read(&a, &format!("{image}.ota_manifest"));
        assert_eq!(manifest_bytes, read(&b, &format!("{image}.ota_manifest")));
        let manifest: serde_json::Value =
            serde_json::from_slice(&manifest_bytes).expect("ota manifest");
        assert_eq!(manifest["format"], "gaia.ota-bundle");
        assert_eq!(manifest["board"], board);
        assert_eq!(manifest["target_triple"], "riscv32imac-unknown-none-elf");
        assert_eq!(manifest["firmware_version"], "0.1.0");
        assert_eq!(manifest["chunk_size"], 64);
        assert_eq!(manifest["total_bytes"], merged.len());
        assert_eq!(manifest["chunk_count"], merged.len().div_ceil(64));
        let bundle = printed_path(&a, &format!("{image}.ota_bundle"));
        let image_file = manifest["image_file"].as_str().expect("image_file");
        assert_eq!(
            std::fs::read(bundle.join(image_file)).expect("bundled image"),
            merged
        );
        let verify: serde_json::Value =
            serde_json::from_slice(&read(&a, &format!("{image}.ota_verify"))).expect("ota verify");
        assert_eq!(verify["format"], "gaia.ota-bundle-verify");
        assert_eq!(verify["verified"], true);
        assert_eq!(verify["board"], board);
    }
    assert_ne!(read(&a, "node_a.image"), read(&a, "node_b.image"));

    // The fleet: both boards in the flash manifest, with the hints, verified
    // against the release tree that carries it.
    let flash_bytes = read(&a, "fleet.flash_manifest");
    assert_eq!(flash_bytes, read(&b, "fleet.flash_manifest"));
    let flash: serde_json::Value = serde_json::from_slice(&flash_bytes).expect("flash manifest");
    assert_eq!(flash["format"], "gaia.flash-manifest");
    assert_eq!(flash["product"], "ota-fleet");
    assert_eq!(flash["image_count"], 2);
    let entries = flash["images"].as_array().expect("images");
    let entry = |name: &str| {
        entries
            .iter()
            .find(|e| e["name"] == name)
            .unwrap_or_else(|| panic!("no {name} in {flash}"))
    };
    for name in ["node_a", "node_b"] {
        let e = entry(name);
        assert_eq!(e["usb_match"][0]["vid"], "0x303a", "{e}");
        assert_eq!(e["usb_match"][0]["pid"], "0x1001", "{e}");
        assert_eq!(
            e["size_bytes"],
            read(&a, &format!("{name}.image")).len(),
            "{e}"
        );
    }
    assert_eq!(entry("node_b")["baud"], 460800);
    assert!(entry("node_a").get("baud").is_none());
    let flash_verify: serde_json::Value =
        serde_json::from_slice(&read(&a, "fleet.flash_verify")).expect("flash verify");
    assert_eq!(flash_verify["format"], "gaia.flash-manifest-verify");
    assert_eq!(flash_verify["verified"], true);
    assert_eq!(flash_verify["image_count"], 2);
    let release = printed_path(&a, "fleet.release");
    assert_eq!(
        std::fs::read(release.join("flash-manifest.json")).expect("release flash manifest"),
        flash_bytes
    );
    assert_eq!(read(&a, "fleet.sha256sums"), read(&b, "fleet.sha256sums"));
}

/// `clip-bundle` packs a recorded frame stream from a component's source
/// tree into a bundle with its manifest and verifies it; two fresh stores
/// make the same bytes, and frames that do not fit the stated geometry stop
/// the build.
#[test]
fn clip_bundle_packs_and_verifies_a_frame_stream() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    std::fs::create_dir_all(root.join("boards/mcu")).expect("mkdir");
    std::fs::write(
        root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\n",
    )
    .expect("board");
    // Three 8x4 frames of one byte a pixel.
    let frames: Vec<u8> = (0..96u8).collect();
    std::fs::create_dir_all(root.join("components/clips/files/wall")).expect("mkdir");
    std::fs::write(root.join("components/clips/files/wall/frames.bin"), &frames).expect("frames");
    std::fs::write(
        root.join("components/clips/component.toml"),
        "version = 1\nname = \"clips\"\n[sources.clips]\npath = \"files\"\n",
    )
    .expect("component");
    let product = |width: u32| {
        format!(
            "version = 1\nname = \"clip-demo\"\n[components]\nclips = \"components/clips/component.toml\"\n\n[[images]]\nname = \"clip\"\nboard = \"boards/mcu/board.toml\"\ncomponents = [\"clips\"]\nrecipe = \"clip-bundle\"\n\n[images.settings]\nclip_path = \"wall/frames.bin\"\nclip_name = \"wall\"\nclip_width = {width}\nclip_height = 4\nclip_fourcc = \"R8\"\nclip_frame_count = 3\nclip_fps_x10 = 600\n"
        )
    };
    std::fs::write(root.join("product.toml"), product(8)).expect("product");
    std::fs::write(root.join("gaia.lock"), "version = 1\n").expect("lock");

    let build_in = |store: &Path| {
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args([
                "build",
                "product.toml",
                "--recipes",
                &recipes_dir.display().to_string(),
            ])
            .current_dir(root)
            .env("GAIA_STORE", store)
            .env("PATH", "")
            .output()
            .expect("gaia build")
    };
    let built = |store: &Path| -> String {
        let out = build_in(store);
        assert!(
            out.status.success(),
            "gaia build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let a = built(&root.join("a/store"));
    let b = built(&root.join("b/store"));

    let manifest_bytes = std::fs::read(printed_path(&a, "clip.manifest")).expect("manifest");
    assert_eq!(
        manifest_bytes,
        std::fs::read(printed_path(&b, "clip.manifest")).expect("manifest b")
    );
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).expect("manifest");
    assert_eq!(manifest["format"], "gaia.clip-bundle");
    assert_eq!(manifest["name"], "wall");
    assert_eq!(manifest["width"], 8);
    assert_eq!(manifest["height"], 4);
    assert_eq!(manifest["fourcc"], "R8");
    assert_eq!(manifest["frame_count"], 3);
    assert_eq!(manifest["fps_x10"], 600);
    assert_eq!(manifest["frame_bytes"], 32);
    assert_eq!(manifest["total_bytes"], 96);
    assert_eq!(manifest["frames"].as_array().expect("frames").len(), 3);
    let bundle = printed_path(&a, "clip.bundle");
    let data_file = manifest["data_file"].as_str().expect("data_file");
    assert_eq!(
        std::fs::read(bundle.join(data_file)).expect("frames"),
        frames
    );
    let verify: serde_json::Value =
        serde_json::from_slice(&std::fs::read(printed_path(&a, "clip.verify")).expect("verify"))
            .expect("verify json");
    assert_eq!(verify["format"], "gaia.clip-bundle-verify");
    assert_eq!(verify["verified"], true);
    assert_eq!(verify["name"], "wall");

    // The same frames stated as 16 wide: 32 bytes a frame where 64 are needed.
    std::fs::write(root.join("product.toml"), product(16)).expect("product");
    let out = build_in(&root.join("c/store"));
    assert!(!out.status.success(), "a wrong geometry must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("requires 64 bytes/frame, got 32"),
        "{stderr}"
    );
}

/// `esp-flash-ota` is `esp-flash-ota-prebuilt` with `build` in place of
/// `source`: stages, edges, outputs, constants and settings stay identical,
/// and the ports the one's `source` fills are the ports the other's `build`
/// fills.
#[test]
fn esp_flash_ota_matches_esp_flash_ota_prebuilt() {
    let recipes = Recipes::load_dir(repo().join("recipes")).expect("the recipes load");
    let built = &recipes.by_name["esp-flash-ota"];
    let prebuilt = &recipes.by_name["esp-flash-ota-prebuilt"];
    assert_eq!(built.stages, prebuilt.stages);
    assert_eq!(built.connects, prebuilt.connects);
    assert_eq!(built.outputs, prebuilt.outputs);
    assert_eq!(built.consts, prebuilt.consts);
    assert_eq!(built.parameters.len(), prebuilt.parameters.len());
    for (name, param) in &built.parameters {
        let other = prebuilt.parameters.get(name).expect(name);
        assert_eq!(other.kind, param.kind, "parameter {name}");
        assert_eq!(other.default, param.default, "parameter {name}");
        assert_eq!(other.sets, param.sets, "parameter {name}");
    }
    assert_eq!(built.inputs.get("build"), prebuilt.inputs.get("source"));
    assert!(built.inputs.get("build").is_some_and(|p| !p.is_empty()));
    assert!(!built.inputs.contains_key("source"));
    let rest = |inputs: &std::collections::BTreeMap<String, Vec<String>>, taken: &str| {
        let mut inputs = inputs.clone();
        inputs.remove(taken);
        inputs
    };
    assert_eq!(
        rest(&built.inputs, "build"),
        rest(&prebuilt.inputs, "source")
    );
}

/// `esp-flash-ota` over a source build: a make build makes the ELF, and the
/// merged image and its OTA bundle are the ones `esp-flash-ota-prebuilt`
/// makes from that same ELF as a source.
#[test]
fn esp_flash_ota_bundles_the_image_of_a_source_build() {
    if !crate::prefetch::available() {
        return;
    }
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let stub = root.join("espflash");
    write_valid_espflash_stub(&stub);
    let write = crate::prefetch::write;

    write(
        &root.join("boards/mcu/board.toml"),
        "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n",
    );
    let elf = minimal_elf32(243, 0x4080_0000, [0x13; 16]);
    // Built: the Makefile makes the ELF in $(OUT).
    std::fs::create_dir_all(root.join("components/built/src")).expect("mkdir");
    std::fs::write(root.join("components/built/src/app.elf"), &elf).expect("elf");
    write(
        &root.join("components/built/src/Makefile"),
        "all:\n\tmkdir -p $(OUT)/bin\n\tcat $(SRC)/app.elf > $(OUT)/bin/app\n",
    );
    crate::prefetch::make_root(&root.join("components/built/root"));
    write(
        &root.join("components/built/component.toml"),
        "version = 1\nname = \"built\"\n[sources.src]\npath = \"src\"\n[sources.root]\npath = \"root\"\n[build]\nbuilder = \"make\"\nsource = \"src\"\noutputs = [\"bin/app\"]\n",
    );
    // Prebuilt: the same ELF, as a source.
    std::fs::create_dir_all(root.join("components/prebuilt/elf/bin")).expect("mkdir");
    std::fs::write(root.join("components/prebuilt/elf/bin/app"), &elf).expect("elf");
    write(
        &root.join("components/prebuilt/component.toml"),
        "version = 1\nname = \"prebuilt\"\n[sources.elf]\npath = \"elf\"\n",
    );
    let image = |name: &str, recipe: &str| {
        format!(
            r#"
[[images]]
name = "{name}"
board = "boards/mcu/board.toml"
components = ["{name}"]
recipe = "{recipe}"

[images.settings]
board = "node"
chip = "esp32c5"
target_triple = "riscv32imac-unknown-none-elf"
firmware_version = "0.1.0"
chunk_size = 64
flash_size = "4mb"
max_bytes = 4194304
"#
        )
    };
    write(
        &root.join("product.toml"),
        &format!(
            "version = 1\nname = \"ota-built\"\n\n[components]\nbuilt = \"components/built/component.toml\"\nprebuilt = \"components/prebuilt/component.toml\"\n{}{}",
            image("built", "esp-flash-ota"),
            image("prebuilt", "esp-flash-ota-prebuilt")
        ),
    );
    write(&root.join("gaia.lock"), "version = 1\n");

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
        .env("GAIA_STORE", root.join("store"))
        .output()
        .expect("gaia build");
    assert!(
        out.status.success(),
        "gaia build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let read = |port: &str| std::fs::read(printed_path(&stdout, port)).expect(port);

    let merged = read("built.image");
    assert_eq!(merged[0], 0xE9);
    assert_eq!(
        merged,
        read("prebuilt.image"),
        "the same ELF, the same image"
    );
    let manifest: serde_json::Value =
        serde_json::from_slice(&read("built.ota_manifest")).expect("ota manifest");
    assert_eq!(manifest["format"], "gaia.ota-bundle");
    assert_eq!(manifest["board"], "node");
    assert_eq!(manifest["firmware_version"], "0.1.0");
    assert_eq!(manifest["total_bytes"], merged.len());
    assert_eq!(read("built.ota_manifest"), read("prebuilt.ota_manifest"));
    let bundle = printed_path(&stdout, "built.ota_bundle");
    let image_file = manifest["image_file"].as_str().expect("image_file");
    assert_eq!(
        std::fs::read(bundle.join(image_file)).expect("bundled image"),
        merged
    );
    let verify: serde_json::Value =
        serde_json::from_slice(&read("built.ota_verify")).expect("ota verify");
    assert_eq!(verify["verified"], true);
}

/// A toolchain that is not an official release names its own release files
/// (a vendor's Rust for a target the official one has not, with the standard
/// library's source for `build_std`): the lock holds each file, and the plan
/// unpacks each and lays them into one sysroot the build takes. Nothing
/// official is asked for.
#[test]
fn a_toolchain_that_names_its_files_plans_one_sysroot_of_them() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let write = crate::prefetch::write;

    let triple = "xtensa-esp32s3-none-elf";
    write(
        &root.join("boards/mcu/board.toml"),
        &format!(
            "version = 1\nname = \"mcu\"\n[target]\narch = \"xtensa\"\nos = \"none\"\ntriple = \"{triple}\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n"
        ),
    );
    let base = "https://example.org/rust/v1.97.0.0";
    std::fs::create_dir_all(root.join("components/fw/src")).expect("mkdir");
    write(
        &root.join("components/fw/component.toml"),
        &format!(
            "version = 1\nname = \"fw\"\n\n[sources.src]\npath = \"src\"\n\n[sources.root]\nimage = \"{IMAGE}\"\nplatform = \"host\"\n\n[sources.toolchain]\nrust = \"1.97.0.0\"\nfiles = [\"{base}/rust-1.97.0.0-{{host}}.tar.xz\", \"{base}/rust-src-1.97.0.0.tar.xz\"]\n\n[build]\nbuilder = \"rust\"\nsource = \"src\"\n[build.settings]\npackage = \"fw\"\nlinker = \"none\"\nicf = \"none\"\nstrip = \"none\"\nbuild_std = \"core,alloc\"\nignore_rust_version = true\n"
        ),
    );
    write(
        &root.join("product.toml"),
        "version = 1\nname = \"mcu-vendor-rust\"\n[components]\nfw = \"components/fw/component.toml\"\n\n[[images]]\nname = \"fw\"\nboard = \"boards/mcu/board.toml\"\ncomponents = [\"fw\"]\nrecipe = \"esp-flash\"\n\n[images.settings]\nchip = \"esp32s3\"\nflash_size = \"16mb\"\nmax_bytes = 4194304\n",
    );
    let host = gaia_describe::rust_host_triple();
    let lock = |files: &[&str]| {
        let entries: String = files
            .iter()
            .enumerate()
            .map(|(n, url)| {
                format!(
                    "[source.\"fw.toolchain.file{n}\"]\nkind = \"download\"\nurl = \"{url}\"\ndigest = \"sha256:{:064x}\"\n",
                    n + 1
                )
            })
            .collect();
        write(
            &root.join("gaia.lock"),
            &format!(
                "version = 1\n\n[source.\"fw.root\"]\nkind = \"image\"\nreference = \"{IMAGE}\"\ndigest = \"{IMAGE_DIGEST}\"\n{entries}"
            ),
        );
    };
    let plan = || {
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
        Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(&args)
            .current_dir(root)
            .env("GAIA_STORE", root.join("store"))
            .output()
            .expect("gaia plan")
    };

    // The lock holds the files as written, `{host}` as this machine's triple.
    let combined = format!("{base}/rust-1.97.0.0-{host}.tar.xz");
    let source = format!("{base}/rust-src-1.97.0.0.tar.xz");
    lock(&[&combined, &source]);
    let out = plan();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in [
        "fw.toolchain.file0.unpacked.tree -> fw.toolchain.releases0",
        "fw.toolchain.file1.unpacked.tree -> fw.toolchain.releases1",
        "fw.toolchain.tree -> fw.build.toolchain",
    ] {
        assert!(text.contains(line), "no `{line}` in:\n{text}");
    }
    assert!(text.contains("gaia.build.rust.sysroot"), "{text}");
    assert!(!text.contains("gaia.build.rust.toolchain"), "{text}");
    assert!(!text.contains("static.rust-lang.org"), "{text}");

    // A lock without the second file: refused, by the file's name.
    lock(&[&combined]);
    let out = plan();
    assert!(!out.status.success());
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(why.contains("fw.toolchain.file1"), "{why}");
}

/// A clone on this machine named for a URL (`--git-local URL=PATH`) reaches
/// a Rust build's vendor step: a git dependency of the crate may be that
/// repository, as a component's own git source may. With no clone named,
/// the step is given none.
#[test]
fn the_clones_named_for_a_url_reach_a_rust_builds_vendor_step() {
    let recipes_dir = repo().join("recipes");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let write = crate::prefetch::write;
    let triple = "riscv32imac-unknown-none-elf";
    write(
        &root.join("boards/mcu/board.toml"),
        &format!(
            "version = 1\nname = \"mcu\"\n[target]\narch = \"riscv32\"\nos = \"none\"\ntriple = \"{triple}\"\n[flash]\nmedium = \"spi-nor\"\nmethods = [\"espflash\"]\n"
        ),
    );
    std::fs::create_dir_all(root.join("components/fw/src")).expect("mkdir");
    write(
        &root.join("components/fw/component.toml"),
        &format!(
            "version = 1\nname = \"fw\"\n\n[sources.src]\npath = \"src\"\n\n[sources.root]\nimage = \"{IMAGE}\"\nplatform = \"host\"\n\n[sources.toolchain]\nrust = \"1.99.0\"\ntargets = [\"{triple}\"]\n\n[build]\nbuilder = \"rust\"\nsource = \"src\"\n[build.settings]\npackage = \"fw\"\n"
        ),
    );
    write(
        &root.join("product.toml"),
        "version = 1\nname = \"mcu-clones\"\n[components]\nfw = \"components/fw/component.toml\"\n\n[[images]]\nname = \"fw\"\nboard = \"boards/mcu/board.toml\"\ncomponents = [\"fw\"]\nrecipe = \"esp-flash\"\n\n[images.settings]\nchip = \"esp32c5\"\nflash_size = \"4mb\"\nmax_bytes = 4194304\n",
    );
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
    write(
        &root.join("gaia.lock"),
        &format!(
            "version = 1\n\n[source.\"fw.root\"]\nkind = \"image\"\nreference = \"{IMAGE}\"\ndigest = \"{IMAGE_DIGEST}\"\n{lock_toolchain}"
        ),
    );
    let clone = root.join("clones/dep");
    std::fs::create_dir_all(&clone).expect("mkdir");
    let url = "https://example.org/org/dep.git";
    let vendor_consts = |extra: &[String]| -> serde_json::Value {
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
        args.extend(extra.iter().cloned());
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(&args)
            .current_dir(root)
            .env("GAIA_STORE", root.join("store"))
            .env("XDG_CONFIG_HOME", root.join("no-config"))
            .output()
            .expect("gaia plan");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("plan JSON");
        doc["graph"]["graph"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|n| n["id"] == "gaia.build.rust.vendor")
            .expect("a vendor step")["consts"]
            .clone()
    };
    assert!(vendor_consts(&[]).get("git_local").is_none());
    let consts = vendor_consts(&[
        "--git-local".to_string(),
        format!("{url}={}", clone.display()),
    ]);
    let given: serde_json::Value =
        serde_json::from_str(consts["git_local"]["value"].as_str().expect("text"))
            .expect("a JSON object");
    assert_eq!(
        given,
        serde_json::json!({ url: [clone.display().to_string()] })
    );
}
