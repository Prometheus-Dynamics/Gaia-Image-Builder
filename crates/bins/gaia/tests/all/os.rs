//! An image with an OS, planned: the ZERO 3E demo example. The board's
//! kernel and bootloader reach the OS step as Buildroot config, pinned by
//! the lock and listed by `gaia plan`; the root filesystem is the OS's tree
//! merged with the component's layer. Plans only: tools are named, not run.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

pub(crate) fn copy_dir(from: &Path, to: &Path) {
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

/// The examples and recipes, copied so a test can change them.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    copy_dir(&repo().join("examples"), &dir.path().join("examples"));
    copy_dir(&repo().join("recipes"), &dir.path().join("recipes"));
    dir
}

fn plan(dir: &Path, extra: &[&str]) -> Output {
    plan_env(dir, extra, &[])
}

/// `plan` with environment variables set for the run.
fn plan_env(dir: &Path, extra: &[&str], env: &[(&str, &str)]) -> Output {
    plan_product_env(
        dir,
        "examples/products/zero-3e-demo/product.toml",
        extra,
        env,
    )
}

fn plan_product(dir: &Path, product: &str, extra: &[&str]) -> Output {
    plan_product_env(dir, product, extra, &[])
}

fn plan_product_env(dir: &Path, product: &str, extra: &[&str], env: &[(&str, &str)]) -> Output {
    let mut args = vec![
        "plan",
        product,
        "--recipes",
        "recipes",
        "--tool",
        "make=/usr/bin/make",
        "--tool",
        "mkfs_erofs=/usr/bin/mkfs.erofs",
        "--tool",
        "veritysetup=/usr/sbin/veritysetup",
        "--tool",
        "bwrap=/usr/bin/bwrap",
        "--tool",
        "mke2fs=/usr/sbin/mke2fs",
        "--tool",
        "debugfs=/usr/sbin/debugfs",
    ];
    args.extend(extra);
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(&args)
        .current_dir(dir)
        .env("GAIA_STORE", dir.join("store"))
        .env("GAIA_JOBS", "4")
        .env_remove("GAIA_CPUS")
        .env_remove("GAIA_BUILDROOT_DL")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("GAIA_EROFS_TOOL")
        .envs(env.iter().copied())
        .output()
        .expect("runs");
    println!("$ gaia {}", args.join(" "));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    out
}

/// The ZERO 3E demo with no `os`: only what a component builds reaches
/// its recipe, so it keeps hello-rust alone, with no install entry (an
/// image with no OS refuses one).
fn without_os(dir: &Path) {
    let product = dir.join("examples/products/zero-3e-demo/product.toml");
    edit(
        &product,
        "os = { provider = \"buildroot\", source = \"buildroot\", fragments = [\"os.fragment\"] }\n",
        "",
    );
    edit(
        &product,
        "components = [\"usb-gadget-network\", \"extlinux\", \"hello-rust\"]",
        "components = [\"hello-rust\"]",
    );
    without_install(dir);
}

/// hello-rust with no install entry: its build output is all it gives.
fn without_install(dir: &Path) {
    edit(
        &dir.join("examples/components/hello-rust/component.toml"),
        "[[install]]\nfrom = \"bin/hello-rust\"\nto = \"/usr/bin/hello-rust\"\nmode = \"0755\"\n",
        "",
    );
}

fn edit(path: &Path, from: &str, to: &str) {
    let text = std::fs::read_to_string(path).expect("read");
    assert!(text.contains(from), "{} has no {from:?}", path.display());
    std::fs::write(path, text.replace(from, to)).expect("write");
}

/// `text` with each run of spaces as one: a plan pads its label column to
/// its longest label, which says nothing about the line.
fn squeezed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !(c == ' ' && out.ends_with(' ')) {
            out.push(c);
        }
    }
    out
}

#[test]
fn the_plan_lists_the_config_the_board_gives() {
    let dir = project();
    // Without the USB sign of life the example board has on: U-Boot's
    // source as the board names it (the option's own plan is tested below).
    sign_of_life(dir.path(), "true", None);
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for line in [
        // Three builds from the one Buildroot tree: the root filesystem,
        // the kernel and the bootloader, each with only its own sources.
        "zero-3e-demo.os                         gaia.os.buildroot",
        "zero-3e-demo.kernel                     gaia.os.buildroot",
        "zero-3e-demo.bootloader                 gaia.os.buildroot",
        // The host tools, built once from the whole config, and given to
        // each of the three.
        "zero-3e-demo.host-tools                 gaia.os.buildroot.host",
        "zero-3e-demo.host-tools.seed -> zero-3e-demo.os.seed",
        "zero-3e-demo.host-tools.seed -> zero-3e-demo.kernel.seed",
        "zero-3e-demo.host-tools.seed -> zero-3e-demo.bootloader.seed",
        "zero-3e-demo.buildroot.tree -> zero-3e-demo.os.source",
        "zero-3e-demo.buildroot.tree -> zero-3e-demo.kernel.source",
        "zero-3e-demo.buildroot.tree -> zero-3e-demo.bootloader.source",
        "zero-3e.linux.tree -> zero-3e-demo.kernel.inputs0",
        "zero-3e.u-boot.tree -> zero-3e-demo.bootloader.inputs0",
        // Each build takes the files it names, each alone: the kernel its
        // fragments, the bootloader its own, and neither the other's.
        "zero-3e-demo.os.files.0.tree -> zero-3e-demo.kernel.inputs1",
        "zero-3e-demo.os.files.3.tree -> zero-3e-demo.bootloader.inputs1",
        // The kernel build's modules, image and device trees are layers of
        // the root filesystem, at the paths Buildroot installs them to.
        "zero-3e-demo.kernel.modules -> zero-3e-demo.kernel.modules.from",
        "zero-3e-demo.kernel.kernel -> zero-3e-demo.kernel.image.from",
        "zero-3e-demo.kernel.device_trees -> zero-3e-demo.kernel.device-trees.from",
        "zero-3e-demo.os.layer.layer -> zero-3e-demo.rootfs.layers0",
        "zero-3e-demo.kernel.modules.layer -> zero-3e-demo.rootfs.layers1",
        "zero-3e-demo.usb-gadget-network.place0.layer -> zero-3e-demo.rootfs.layers2",
        // The recipe takes each root without the toolchain runtime
        // libraries nothing in it links.
        "zero-3e-demo.rootfs.tree -> zero-3e-demo.rootfs.runtime-libs.tree",
        "zero-3e-demo.rootfs.runtime-libs.tree -> zero-3e-demo::root.tree",
        // The slot's tree is the same without the kernel's boot files.
        "zero-3e-demo.kernel.modules.layer -> zero-3e-demo.system.layers1",
        "zero-3e-demo.system.tree -> zero-3e-demo.system.runtime-libs.tree",
        "zero-3e-demo.system.runtime-libs.tree -> zero-3e-demo::erofs.tree",
        // The board's raw area, from the bootloader build's output.
        "zero-3e-demo.bootloader.bootloader -> zero-3e-demo.blob.u-boot.from",
        "zero-3e-demo.blob.u-boot.blob -> zero-3e-demo.blobs.blobs0",
        "zero-3e-demo.blobs.list -> zero-3e-demo::disk.blobs",
        // And U-Boot's config from it, which the disk checks the
        // environment's places against.
        "zero-3e-demo.bootloader.bootloader -> zero-3e-demo::disk.bootloader",
        "zero-3e-demo.disk-layout  gaia:disk-layout  gpt, board partitions uboot-env",
        // The slot, a file in the data partition.
        "zero-3e-demo::verity.image -> zero-3e-demo::slot.file",
        "zero-3e-demo::slot.tree -> zero-3e-demo::data.tree",
        // The config, by rule from the board, at the locked commits.
        "BR2_aarch64=y",
        "BR2_cortex_a55=y",
        "BR2_LINUX_KERNEL_CUSTOM_REPO_VERSION=\"d50d994bffa3c7c6db2d8bc4c5f0c55e3f46b0cd\"",
        "BR2_LINUX_KERNEL_USE_ARCH_DEFAULT_CONFIG=y",
        "BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES=\"@files.0@/linux.fragment @files.1@/linux.fragment\"",
        "BR2_LINUX_KERNEL_INTREE_DTS_NAME=\"rockchip/rk3566-radxa-zero-3e\"",
        "BR2_LINUX_KERNEL_CUSTOM_DTS_DIR=\"@files.2@\"",
        "BR2_TARGET_UBOOT_BOARD_DEFCONFIG=\"radxa-zero-3-rk3566\"",
        "BR2_TARGET_UBOOT_CUSTOM_MAKEOPTS=\"ROCKCHIP_TPL=@zero-3e.rkbin@/bin/rk35/rk3566_ddr_1056MHz_v1.23.bin\"",
        "BR2_TARGET_ARM_TRUSTED_FIRMWARE_PLATFORM=\"rk3568\"",
        "inputs zero-3e.linux files.0 files.1 files.2, built from LINUX=zero-3e.linux",
        "built from UBOOT=zero-3e.u-boot ARM_TRUSTED_FIRMWARE=zero-3e.tf-a",
        // The root filesystem's build has neither.
        "zero-3e-demo.os  gaia:os-config  fragments board.target gaia.parallel gaia.strip image.0.os.fragment, inputs files.4\n",
        // A Rust component: its crates from its Cargo.lock, its target from
        // the board, its binary placed in the root filesystem.
        "hello-rust.vendor                       gaia.build.rust.vendor",
        "hello-rust.src.tree -> hello-rust.vendor.source",
        "hello-rust.vendor.vendor -> hello-rust.build.vendor",
        "hello-rust.root.rootfs -> hello-rust.build.root",
        "hello-rust.build.tree -> zero-3e-demo.hello-rust.place0.from",
        // The image's own fragment, last.
        "[image.0.os.fragment]",
        "BR2_TARGET_GENERIC_HOSTNAME=\"zero3e\"",
        "/etc/init.d/S41usb0 /etc/udhcpd.usb0.conf",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}"
        );
    }
}

#[test]
fn a_rust_component_takes_its_target_from_the_board() {
    let dir = project();
    let out = plan(dir.path(), &["--json"]);
    assert!(out.status.success());
    let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let build = nodes
        .iter()
        .find(|n| n["label"] == "hello-rust.build")
        .expect("the build");
    println!("{}", build["consts"]);
    assert_eq!(
        build["consts"]["triple"]["value"],
        "aarch64-unknown-linux-musl"
    );
    assert_eq!(build["consts"]["cpu"]["value"], "cortex-a55");
    assert_eq!(build["consts"]["package"]["value"], "hello-rust");
}

#[test]
fn the_json_plan_has_the_os_config_as_a_host_input() {
    let dir = project();
    let out = plan(dir.path(), &["--json"]);
    assert!(out.status.success());
    let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let inputs = both["host_inputs"].as_array().expect("host inputs");
    let os = inputs
        .iter()
        .find(|i| i["port"] == "zero-3e-demo.os.kernel")
        .expect("the kernel's config");
    assert_eq!(os["type"], "gaia:os-config");
    let names: Vec<&str> = os["value"]["fragments"]
        .as_array()
        .expect("fragments")
        .iter()
        .map(|f| f["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        names,
        [
            "gaia.no-root",
            "board.target",
            "board.kernel",
            "gaia.parallel",
            "image.0.os.fragment"
        ]
    );
    // The kernel's build makes no root: no init, no /bin/sh, no BusyBox.
    assert_eq!(
        os["value"]["fragments"][0]["text"],
        "BR2_INIT_NONE=y\nBR2_SYSTEM_BIN_SH_NONE=y\n# BR2_PACKAGE_BUSYBOX is not set\n"
    );
    assert_eq!(os["value"]["overrides"][0]["package"], "LINUX");
    let host = inputs
        .iter()
        .find(|i| i["port"] == "buildroot-host")
        .expect("the host");
    assert_eq!(host["value"]["jobs"], 4);
}

#[test]
fn a_board_change_changes_the_config() {
    let dir = project();
    edit(
        &dir.path().join("examples/boards/zero-3e/board.toml"),
        "platform = \"rk3568\"",
        "platform = \"rk3588\"",
    );
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("BR2_TARGET_ARM_TRUSTED_FIRMWARE_PLATFORM=\"rk3588\""));
}

/// The kernel image and device trees are in `/boot` of the bring-up root
/// only: the slot's tree has the modules and not the boot files.
#[test]
fn the_slots_tree_has_no_kernel_boot_files() {
    let dir = project();
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("zero-3e-demo.kernel.image.layer -> zero-3e-demo.rootfs.layers"));
    assert!(!text.contains("zero-3e-demo.kernel.image.layer -> zero-3e-demo.system.layers"));
    assert!(!text.contains("zero-3e-demo.kernel.device-trees.layer -> zero-3e-demo.system.layers"));
}

#[test]
fn a_boards_patches_are_applied_to_the_source_the_build_overrides_with() {
    let dir = project();
    // Without the USB sign of life, which patches U-Boot.
    sign_of_life(dir.path(), "true", None);
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    std::fs::create_dir_all(board_dir.join("patches/linux")).expect("mkdir");
    std::fs::write(board_dir.join("patches/linux/0001-a.patch"), "x").expect("write");
    edit(
        &board,
        "device_tree_dir = \"assets/dts\"",
        "device_tree_dir = \"assets/dts\"\npatches = [{ file = \"patches/linux\" }]",
    );
    edit(
        &board,
        "platform = \"rk3568\"",
        "platform = \"rk3568\"\npatches = [{ source = \"rkbin\", path = \"tools/tf-a\" }]",
    );
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = String::from_utf8_lossy(&out.stdout)
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for line in [
        // The kernel's source, patched by the board's directory, is what
        // the kernel build takes.
        "zero-3e-demo.os.zero-3e.linux.patched gaia.source.patch",
        "-> zero-3e-demo.os.zero-3e.linux.patched.source",
        "zero-3e-demo.os.zero-3e.linux.patch0.tree -> zero-3e-demo.os.zero-3e.linux.patched.patches0",
        "zero-3e-demo.os.zero-3e.linux.patched.tree -> zero-3e-demo.kernel.inputs",
        // TF-A's, by a directory of one of the board's sources.
        "zero-3e-demo.os.zero-3e.tf-a.patched gaia.source.patch",
        "-> zero-3e-demo.os.zero-3e.tf-a.patched.patches0",
        "zero-3e-demo.os.zero-3e.tf-a.patched.tree -> zero-3e-demo.bootloader.inputs",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    // U-Boot has none: its source goes in as it is.
    assert!(!text.contains("u-boot.patched"), "{text}");
    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let consts = |label: &str| {
        &nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"))["consts"]
    };
    assert_eq!(
        consts("zero-3e-demo.os.zero-3e.linux.patched")["paths"]["value"],
        "[\"\"]"
    );
    assert_eq!(
        consts("zero-3e-demo.os.zero-3e.tf-a.patched")["paths"]["value"],
        "[\"tools/tf-a\"]"
    );
    // Each build overrides the package with the patched tree, never the
    // source as it is.
    let overrides: Vec<(String, String)> = both["host_inputs"]
        .as_array()
        .expect("host inputs")
        .iter()
        .flat_map(|input| {
            input["value"]["overrides"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .map(|o| {
            (
                o["package"].as_str().expect("package").to_string(),
                o["input"].as_str().expect("input").to_string(),
            )
        })
        .collect();
    for (package, input) in [
        ("LINUX", "zero-3e.linux.patched"),
        ("ARM_TRUSTED_FIRMWARE", "zero-3e.tf-a.patched"),
        ("UBOOT", "zero-3e.u-boot"),
    ] {
        let used: Vec<&str> = overrides
            .iter()
            .filter(|(p, _)| p == package)
            .map(|(_, i)| i.as_str())
            .collect();
        assert!(
            !used.is_empty() && used.iter().all(|i| *i == input),
            "{package}: {used:?}"
        );
    }

    // What is refused, at its key.
    for (from, to, why) in [
        (
            "patches = [{ file = \"patches/linux\" }]",
            "patches = [{ file = \"patches/none\" }]",
            "kernel.patches[0].file",
        ),
        (
            "patches = [{ source = \"rkbin\", path = \"tools/tf-a\" }]",
            "patches = [{ source = \"nope\", path = \"tools/tf-a\" }]",
            "bootloader.trusted_firmware.patches[0].source",
        ),
        (
            "patches = [{ file = \"patches/linux\" }]",
            "patches = [{ input = \"x\" }]",
            "kernel.patches[0]",
        ),
    ] {
        edit(&board, from, to);
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2), "{to}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(why), "{to}: {err}");
        edit(&board, to, from);
    }
}

#[test]
fn a_boards_overlays_are_built_by_the_kernel_build() {
    let dir = project();
    let board = dir.path().join("examples/boards/zero-3e/board.toml");
    edit(
        &board,
        "device_tree_dir = \"assets/dts\"",
        "device_tree_dir = \"assets/dts\"\noverlays = [\"overlays/first\", \"overlays/second-board\"]",
    );
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(
            "BR2_LINUX_KERNEL_INTREE_DTSO_NAMES=\"overlays/first overlays/second-board\""
        ),
        "{text}"
    );
    edit(&board, "\"overlays/first\"", "\"overlays/first.dtbo\"");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("kernel.overlays[0]"), "{err}");
    assert!(err.contains("with no extension"), "{err}");
}

/// A board's extra in-tree device trees follow its own in Buildroot's list
/// (the first is the one booted); a name with an extension, one above the
/// directory, or extras without the board's own device tree are refused at
/// their key; a board without the key has its one name, as before.
#[test]
fn a_boards_extra_device_trees_follow_its_own() {
    let dir = project();
    let board = dir.path().join("examples/boards/zero-3e/board.toml");
    let before = String::from_utf8_lossy(&plan(dir.path(), &[]).stdout).into_owned();
    assert!(
        before.contains("BR2_LINUX_KERNEL_INTREE_DTS_NAME=\"rockchip/rk3566-radxa-zero-3e\""),
        "{before}"
    );
    edit(
        &board,
        "device_tree_dir = \"assets/dts\"",
        "device_tree_dir = \"assets/dts\"\nextra_device_trees = [\"overlays/overlay_map\", \"overlays/hat_map\"]",
    );
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(
            "BR2_LINUX_KERNEL_INTREE_DTS_NAME=\"rockchip/rk3566-radxa-zero-3e overlays/overlay_map overlays/hat_map\""
        ),
        "{text}"
    );
    for (bad, key, why) in [
        (
            "\"overlays/hat_map.dtb\"",
            "kernel.extra_device_trees[1]",
            "with no extension",
        ),
        (
            "\"../hat_map\"",
            "kernel.extra_device_trees[1]",
            "with no extension",
        ),
    ] {
        edit(&board, "\"overlays/hat_map\"", bad);
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2), "{bad}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(key) && err.contains(why), "{bad}: {err}");
        edit(&board, bad, "\"overlays/hat_map\"");
    }
    edit(
        &board,
        "device_tree = \"rockchip/rk3566-radxa-zero-3e\"",
        "",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("kernel.extra_device_trees"), "{err}");
    assert!(err.contains("the board names no `device_tree`"), "{err}");
}

#[test]
fn a_big_little_pair_is_buildroots_option_and_the_little_core_for_rust() {
    let dir = project();
    edit(
        &dir.path().join("examples/boards/zero-3e/board.toml"),
        "cpu = \"cortex-a55\"",
        "cpu = \"cortex-a76.cortex-a55\"",
    );
    let out = plan(dir.path(), &["--json"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("BR2_cortex_a76_a55=y"),
        "Buildroot's name for the pair"
    );
    assert!(!text.contains("BR2_cortex_a76_cortex_a55"));
    let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let build = nodes
        .iter()
        .find(|n| n["label"] == "hello-rust.build")
        .expect("the build");
    assert_eq!(build["consts"]["cpu"]["value"], "cortex-a55");
}

#[test]
fn a_blob_name_that_is_no_make_variable_is_an_error_at_its_key() {
    let dir = project();
    edit(
        &dir.path().join("examples/boards/zero-3e/board.toml"),
        "ROCKCHIP_TPL = {",
        "tpl = {",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("board.toml"), "{err}");
    assert!(err.contains("bootloader.blobs.tpl"), "{err}");
    assert!(err.contains("not a make variable"), "{err}");
}

#[test]
fn an_unlocked_board_source_says_to_lock() {
    let dir = project();
    let lock = dir.path().join("examples/products/zero-3e-demo/gaia.lock");
    edit(
        &lock,
        "[source.\"zero-3e.linux\"]",
        "[source.\"zero-3e.other\"]",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("zero-3e.linux is not in the lock; lock it first"),
        "{err}"
    );
}

/// A recipe that signs the OS's bootloader files: the `bootloader` input
/// is the OS step's `bootloader` output.
#[test]
fn a_recipe_input_takes_the_os_boot_files_by_what_they_are() {
    let dir = project();
    edit(
        &dir.path().join("recipes/sd-image.toml"),
        "bootloader = [\"disk.bootloader\"]\n",
        "bootloader = [\"verity.device\"]\n",
    );
    // The types differ (an artifact into a string), so the planner refuses
    // it, naming the edge: the input reached the OS step's output.
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("`gaia.os.buildroot`.bootloader -> `gaia.verity`.device"),
        "{err}"
    );
}

#[test]
fn the_boards_raw_area_needs_an_image_with_an_os() {
    let dir = project();
    without_os(dir.path());
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("writes the board's `u-boot` area from the OS's bootloader output; this image has no `os`"),
        "{err}"
    );
}

#[test]
fn content_on_a_partition_in_the_table_is_an_error_at_its_key() {
    let dir = project();
    edit(
        &dir.path().join("examples/boards/rk35xx/family.toml"),
        "size = \"128K\"\n",
        "size = \"128K\"\ncontent = \"env.bin\"\n",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("partitions[1].content"), "{err}");
    assert!(err.contains("only an area outside the table"), "{err}");
}

#[test]
fn a_recipe_that_takes_os_needs_an_image_with_one() {
    let dir = project();
    without_os(dir.path());
    edit(
        &dir.path().join("recipes/sd-image.toml"),
        "blobs = [\"disk.blobs\"]\n",
        "",
    );
    edit(
        &dir.path().join("recipes/sd-image.toml"),
        "bootloader = [\"disk.bootloader\"]\n",
        "kernel = [\"verity.device\"]\n",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("boot files as `kernel`; this image has no `os`"),
        "{err}"
    );
}

/// The users and groups an image declares removed from the OS's users table
/// reach the root's build, by name, and no other part's (the kernel's and
/// the bootloader's have no users, and keep their keys). A bad entry is
/// refused by its key.
#[test]
fn an_images_removed_accounts_reach_the_roots_build() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let text = std::fs::read_to_string(&product).expect("read");
    let with = |lists: &str| {
        std::fs::write(
            &product,
            text.replace("budget = \"1G\"\n", &format!("budget = \"1G\"\n{lists}\n")),
        )
        .expect("write");
    };
    let removed = |part: &str| {
        let out = plan(dir.path(), &["--json"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        let inputs = both["host_inputs"].as_array().expect("host inputs");
        let os = inputs
            .iter()
            .find(|i| i["port"] == format!("zero-3e-demo.os{part}"))
            .unwrap_or_else(|| panic!("no config for {part:?}"));
        os["value"]["removed_accounts"].clone()
    };
    // None listed: the field is not there at all, so no config changes.
    assert!(removed("").is_null());
    with(
        "removed_accounts = [{ name = \"dbus\", reason = \"post-fakeroot trim\" }, { name = \"sshd\", reason = \"no ssh in this image\" }]",
    );
    assert_eq!(removed(""), serde_json::json!(["dbus", "sshd"]));
    assert!(removed(".kernel").is_null());
    assert!(removed(".bootloader").is_null());
    for (lists, says) in [
        (
            "removed_accounts = [{ name = \"dbus\", reason = \" \" }]",
            "images[0].removed_accounts[0]: `dbus` has no reason",
        ),
        (
            "removed_accounts = [{ name = \"d bus\", reason = \"x\" }]",
            "images[0].removed_accounts[0]: `d bus` is not a user's or group's name",
        ),
        (
            "removed_accounts = [{ name = \"dbus\", reason = \"x\" }, { name = \"dbus\", reason = \"y\" }]",
            "images[0].removed_accounts[1]: `dbus` is listed twice",
        ),
        (
            "removed_accounts = [{ name = \"dbus\" }]",
            "missing field `reason`",
        ),
    ] {
        with(lists);
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2), "{lists}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(says), "{lists}: {err}");
    }
}

/// An image's root goes through the runtime-library step, and the image's
/// two lists reach it (the slot's tree too): the libraries it removes
/// besides the toolchain's, and the toolchain's it keeps, each with its
/// reason. A name the step would refuse is refused in the plan, by its key.
#[test]
fn an_images_library_lists_reach_the_runtime_library_step() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let text = std::fs::read_to_string(&product).expect("read");
    let with = |lists: &str| {
        std::fs::write(
            &product,
            text.replace("budget = \"1G\"\n", &format!("budget = \"1G\"\n{lists}\n")),
        )
        .expect("write");
    };
    let constant = |json: &serde_json::Value, label: &str, input: &str| {
        let nodes = json["graph"]["graph"]["nodes"].as_array().expect("nodes");
        let node = nodes
            .iter()
            .find(|node| node["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"));
        node["consts"][input]["value"].clone()
    };
    // No list: the step is there, with neither.
    let out = plan(dir.path(), &["--json"]);
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    for label in [
        "zero-3e-demo.rootfs.runtime-libs",
        "zero-3e-demo.system.runtime-libs",
    ] {
        assert!(constant(&json, label, "extra").is_null());
        assert!(constant(&json, label, "keep").is_null());
    }
    with(
        "prune_libs = [{ lib = \"libgpiodcxx\", reason = \"built whenever the toolchain has C++\" }]\nkeep_runtime_libs = [{ lib = \"libgomp\", reason = \"loaded by name\" }]",
    );
    let out = plan(dir.path(), &["--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    for label in [
        "zero-3e-demo.rootfs.runtime-libs",
        "zero-3e-demo.system.runtime-libs",
    ] {
        assert_eq!(
            constant(&json, label, "extra"),
            "[{\"lib\":\"libgpiodcxx\",\"reason\":\"built whenever the toolchain has C++\"}]"
        );
        assert_eq!(
            constant(&json, label, "keep"),
            "[{\"lib\":\"libgomp\",\"reason\":\"loaded by name\"}]"
        );
    }
    for (lists, says) in [
        (
            "keep_runtime_libs = [{ lib = \"libgpiod\", reason = \"x\" }]",
            "images[0].keep_runtime_libs[0]: `libgpiod` is not a toolchain runtime library the build removes (those are libatomic, libgdruntime, libgfortran, libgomp, libgphobos, libquadmath, libssp, libstdc++), so there is nothing to keep",
        ),
        (
            "prune_libs = [{ lib = \"libgcc_s\", reason = \"x\" }]",
            "images[0].prune_libs[0]: libgcc_s is loaded by name at run time",
        ),
        (
            "prune_libs = [{ lib = \"libstdc++\", reason = \"x\" }]",
            "images[0].prune_libs[0]: libstdc++ is a toolchain runtime library, removed already when nothing links it",
        ),
        (
            "prune_libs = [{ lib = \"libgpiodcxx.so.2\", reason = \"x\" }]",
            "images[0].prune_libs[0]: `libgpiodcxx.so.2` is not a library's name",
        ),
        (
            "prune_libs = [{ lib = \"gpiodcxx\", reason = \"x\" }]",
            "images[0].prune_libs[0]: `gpiodcxx` is not a library's name",
        ),
        (
            "keep_runtime_libs = [{ lib = \"libgomp\", reason = \" \" }]",
            "images[0].keep_runtime_libs[0]: `libgomp` has no reason",
        ),
        (
            "prune_libs = [{ lib = \"libx\", reason = \"x\" }, { lib = \"libx\", reason = \"y\" }]",
            "images[0].prune_libs[1]: `libx` is listed twice",
        ),
        (
            "prune_libs = [{ lib = \"libx\" }]",
            "missing field `reason`",
        ),
    ] {
        with(lists);
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2), "{lists}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(says), "{lists}: {err}");
    }
    // An image with no OS has no such root: a list there names nothing.
    with("prune_libs = [{ lib = \"libx\", reason = \"x\" }]");
    without_os(dir.path());
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("prune_libs") && (err.contains("this image has no `os`")),
        "{err}"
    );
}

/// An image's promise of libraries: its runtime libraries reach the step as
/// kept, with the promise as the reason, and the whole list as what the root
/// must have. The lock holds it, and a library leaving it at the same level
/// is refused by name; with a new level it is a lock to write again.
#[test]
fn an_images_promised_libraries_reach_the_step_and_the_lock() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let lock = dir.path().join("examples/products/zero-3e-demo/gaia.lock");
    let text = std::fs::read_to_string(&product).expect("read");
    let locked = std::fs::read_to_string(&lock).expect("read");
    let promise_released = |level: u32, libs: &[&str], released: Option<u32>| {
        let quoted: Vec<String> = libs.iter().map(|l| format!("\"{l}\"")).collect();
        let released = released
            .map(|r| format!(", released = {r}"))
            .unwrap_or_default();
        std::fs::write(
            &product,
            text.replace(
                "budget = \"1G\"\n",
                &format!(
                    "budget = \"1G\"\nbase_libs = {{ level = {level}, libs = [{}], reason = \"add-ons link them\"{released} }}\n",
                    quoted.join(", ")
                ),
            ),
        )
        .expect("write");
    };
    let promise = |level: u32, libs: &[&str]| promise_released(level, libs, None);
    let lock_with = |level: u32, libs: &str| {
        std::fs::write(
            &lock,
            format!(
                "{locked}\n[source.\"base-libs.zero-3e-demo\"]\nkind = \"promise\"\nlevel = \"{level}\"\nlibs = \"{libs}\"\n"
            ),
        )
        .expect("lock");
    };
    promise(1, &["libstdc++", "libc", "libm"]);
    lock_with(1, "libc,libm,libstdc++");
    let out = plan(dir.path(), &["--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let nodes = json["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let node = nodes
        .iter()
        .find(|node| node["label"] == "zero-3e-demo.rootfs.runtime-libs")
        .expect("the step");
    assert_eq!(
        node["consts"]["keep"]["value"],
        "[{\"lib\":\"libstdc++\",\"reason\":\"promised at base_libs level 1: add-ons link them\"}]"
    );
    assert_eq!(
        node["consts"]["require"]["value"],
        "[\"libc\",\"libm\",\"libstdc++\"]"
    );

    let gaia = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(args)
            .arg(&product)
            .current_dir(dir.path())
            .output()
            .expect("gaia runs")
    };
    let promised = || {
        let text = std::fs::read_to_string(&lock).expect("lock");
        let at = text
            .find("[source.\"base-libs.zero-3e-demo\"]")
            .expect("the promise");
        text[at..].split("\n\n").next().expect("entry").to_string()
    };
    let behind = |out: std::process::Output| {
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(!out.status.success());
        assert!(
            err.contains("locked for something else: base-libs.zero-3e-demo"),
            "{err}"
        );
    };

    // Before a release the list changes freely: libm leaves at level 1,
    // and the lock is only behind.
    promise(1, &["libstdc++", "libc"]);
    assert!(gaia(&["validate"]).status.success());
    behind(gaia(&["lock", "--check"]));
    lock_with(1, "libc,libstdc++");
    gaia(&["lock", "--check"])
        .status
        .success()
        .then_some(())
        .expect("in step");

    // A release of level 1 is recorded in the lock.
    promise_released(1, &["libstdc++", "libc"], Some(1));
    behind(gaia(&["lock", "--check"]));
    let out = gaia(&["lock"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        promised().ends_with("level = \"1\"\nlibs = \"libc,libstdc++\"\nreleased = \"1\""),
        "{}",
        promised()
    );

    // From then libc leaving at level 1 is refused by validate,
    // `gaia lock --check` and `gaia lock`, by name, and the lock stays.
    promise_released(1, &["libstdc++"], Some(1));
    for args in [&["validate"][..], &["lock", "--check"][..], &["lock"][..]] {
        let out = gaia(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?} passed");
        assert!(
            err.contains("base-libs.zero-3e-demo")
                && err.contains("libc would leave it at the same level"),
            "{args:?}: {err}"
        );
    }
    assert!(
        promised().contains("libs = \"libc,libstdc++\""),
        "{}",
        promised()
    );
    // Nor is the release taken back to get round it.
    promise(1, &["libstdc++"]);
    let out = gaia(&["validate"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(err.contains("a release is not taken back"), "{err}");

    // With a new level, the lock is only behind.
    promise_released(2, &["libstdc++"], Some(1));
    assert!(gaia(&["validate"]).status.success());
    behind(gaia(&["lock", "--check"]));
    let out = gaia(&["lock"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        promised().ends_with("level = \"2\"\nlibs = \"libstdc++\"\nreleased = \"1\""),
        "{}",
        promised()
    );
    let out = plan(dir.path(), &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The board's areas name the U-Boot files they are written from, and the
/// bootloader's build installs them from that: a custom name for a file of
/// U-Boot's own, a format for one of Buildroot's, the SPL for the SPL's.
/// Nothing is set for a file that is not U-Boot's. An image's line may
/// repeat or add to what the board needs; one that undoes it is refused.
#[test]
fn the_boards_areas_set_the_u_boot_files_the_build_installs() {
    let dir = project();
    let bootloader = |product: &str, image: &str| {
        let out = plan_product(dir.path(), product, &["--json"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        let inputs = both["host_inputs"].as_array().expect("host inputs");
        let os = inputs
            .iter()
            .find(|i| i["port"] == format!("{image}.os.bootloader"))
            .expect("the bootloader's config");
        let fragments = os["value"]["fragments"].as_array().expect("fragments");
        let board = fragments
            .iter()
            .find(|f| f["name"] == "board.bootloader")
            .expect("the board's fragment");
        let all: String = fragments
            .iter()
            .map(|f| f["text"].as_str().expect("text").to_string())
            .collect();
        (board["text"].as_str().expect("text").to_string(), all)
    };
    // A file of U-Boot's own under its own name, from the board alone: the
    // image's fragment has no line for it.
    let fragment = dir
        .path()
        .join("examples/products/zero-3e-demo/os.fragment");
    assert!(
        !std::fs::read_to_string(&fragment)
            .expect("read")
            .contains("BR2_TARGET_UBOOT_FORMAT")
    );
    let (board, all) = bootloader(
        "examples/products/zero-3e-demo/product.toml",
        "zero-3e-demo",
    );
    assert!(
        board.ends_with(
            "BR2_TARGET_UBOOT_FORMAT_CUSTOM=y\nBR2_TARGET_UBOOT_FORMAT_CUSTOM_NAME=\"u-boot-rockchip.bin\"\n"
        ),
        "{board}"
    );
    assert_eq!(
        all.matches("BR2_TARGET_UBOOT_FORMAT_CUSTOM_NAME").count(),
        1
    );
    // The SPL's file and one of Buildroot's formats; OpenSBI's fw_jump.bin is
    // not U-Boot's, and no U-Boot line is made for it.
    let (board, _) = bootloader("examples/products/k230d-zero/product.toml", "k230d-zero");
    assert!(
        board.ends_with(
            "BR2_TARGET_UBOOT_SPL=y\nBR2_TARGET_UBOOT_SPL_NAME=\"spl/u-boot-spl.bin\"\nBR2_TARGET_UBOOT_FORMAT_BIN=y\n"
        ),
        "{board}"
    );
    assert!(
        !board.contains("FORMAT_CUSTOM") && !board.contains("fw_jump"),
        "{board}"
    );

    // An image that says the same, or names more files, keeps working.
    let text = std::fs::read_to_string(&fragment).expect("read");
    let with = |line: &str| std::fs::write(&fragment, format!("{text}{line}\n")).expect("write");
    for line in [
        "BR2_TARGET_UBOOT_FORMAT_CUSTOM=y\nBR2_TARGET_UBOOT_FORMAT_CUSTOM_NAME=\"u-boot-rockchip.bin\"",
        "BR2_TARGET_UBOOT_FORMAT_CUSTOM_NAME=\"idbloader.img u-boot-rockchip.bin\"",
        "BR2_TARGET_UBOOT_FORMAT_IMG=y",
    ] {
        with(line);
        let out = plan(dir.path(), &[]);
        assert!(
            out.status.success(),
            "{line}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // One that undoes what the board needs is refused, by its file and line.
    for (line, says) in [
        (
            "BR2_TARGET_UBOOT_FORMAT_CUSTOM_NAME=\"u-boot.itb\"",
            "images[0].os.fragments[0]: `BR2_TARGET_UBOOT_FORMAT_CUSTOM_NAME=\"u-boot.itb\"` in os.fragment disagrees with the board zero-3e: its area 'u-boot' is written from U-Boot's `u-boot-rockchip.bin`, which the build installs with `BR2_TARGET_UBOOT_FORMAT_CUSTOM_NAME=\"u-boot-rockchip.bin\"` (set from the board already); remove the line",
        ),
        (
            "# BR2_TARGET_UBOOT_FORMAT_CUSTOM is not set",
            "`# BR2_TARGET_UBOOT_FORMAT_CUSTOM is not set` in os.fragment disagrees with the board zero-3e",
        ),
    ] {
        with(line);
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2), "{line}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(says), "{line}: {err}");
    }
}

/// A component states a kernel contract: a file in one of its sources. The
/// kernel's build gets that file alone (not the whole source), with the
/// board's storage drivers and the image's kind.
#[test]
fn a_components_kernel_contract_is_checked_in_the_kernels_build() {
    let dir = project();
    let component = dir
        .path()
        .join("examples/components/hello-rust/component.toml");
    let board = dir.path().join("examples/boards/zero-3e/board.toml");
    std::fs::write(
        dir.path()
            .join("examples/components/hello-rust/src/slot-kernel.toml"),
        "version = 2\n",
    )
    .expect("write");
    edit(
        &component,
        "[build]\n",
        "[requires]\nkernel_contract = { source = \"src\", path = \"slot-kernel.toml\" }\n\n[build]\n",
    );
    edit(
        &board,
        "device_tree_dir = \"assets/dts\"",
        "device_tree_dir = \"assets/dts\"\nstorage_drivers = [\"CONFIG_MMC_DW_ROCKCHIP\", \"CONFIG_MMC_SDHCI_OF_DWCMSHC\"]",
    );
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for line in [
        "zero-3e-demo.os.contract.hello-rust     gaia.tree.pick",
        "hello-rust.src.tree -> zero-3e-demo.os.contract.hello-rust.tree",
        "zero-3e-demo.os.contract.hello-rust.tree -> zero-3e-demo.kernel.inputs",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    // Only the kernel's build has it.
    assert!(!text.contains("zero-3e-demo.os.contract.hello-rust.tree -> zero-3e-demo.os.inputs"));
    assert!(
        !text
            .contains("zero-3e-demo.os.contract.hello-rust.tree -> zero-3e-demo.bootloader.inputs")
    );

    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let kernel = both["host_inputs"]
        .as_array()
        .expect("host inputs")
        .iter()
        .find(|i| i["port"] == "zero-3e-demo.os.kernel")
        .expect("the kernel's config");
    let contract = &kernel["value"]["kernel_contracts"][0];
    println!("{contract}");
    assert_eq!(contract["input"], "contract.hello-rust");
    assert_eq!(contract["path"], "slot-kernel.toml");
    assert_eq!(contract["asked_by"], "hello-rust");
    assert_eq!(contract["board"], "zero-3e");
    assert_eq!(contract["kind"], "disk");
    assert_eq!(
        contract["firmware"], "",
        "this board has no boot firmware of its own"
    );
    assert_eq!(
        contract["storage_drivers"][1],
        "CONFIG_MMC_SDHCI_OF_DWCMSHC"
    );

    // A driver not written as the kernel's config writes it.
    edit(&board, "\"CONFIG_MMC_DW_ROCKCHIP\"", "\"MMC_DW_ROCKCHIP\"");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("kernel.storage_drivers"), "{err}");
    assert!(
        err.contains("`MMC_DW_ROCKCHIP` is not an option as the kernel's .config writes it"),
        "{err}"
    );
    edit(&board, "\"MMC_DW_ROCKCHIP\"", "\"CONFIG_MMC_DW_ROCKCHIP\"");

    // A source the component does not have.
    edit(
        &component,
        "source = \"src\", path = \"slot-kernel.toml\"",
        "source = \"lemnos\", path = \"slot-kernel.toml\"",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("requires.kernel_contract.source"), "{err}");
    assert!(err.contains("no source named `lemnos`"), "{err}");
}

/// A board states files that describe it to other programs, by name; a
/// component installs one by that name, whatever the board is.
#[test]
fn a_component_installs_the_boards_description_by_name() {
    let dir = project();
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    let component = dir
        .path()
        .join("examples/components/usb-gadget-network/component.toml");
    let add_install = "[[install]]\nfrom = { description = \"daemon\" }\nto = \"/etc/daemon/board.toml\"\nmode = \"0644\"\n";
    let text = std::fs::read_to_string(&component).expect("read");
    std::fs::write(&component, format!("{text}\n{add_install}")).expect("write");

    // The board states none: an error at the install, naming both.
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    println!("{err}");
    assert!(err.contains("install[2].from.description"), "{err}");
    assert!(
        err.contains(
            "usb-gadget-network installs the board's description `daemon`, and the board zero-3e"
        ),
        "{err}"
    );
    assert!(
        err.contains("states none of that name under [descriptions]"),
        "{err}"
    );

    // Stated, and the file is not there: an error at the board's key.
    let text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        format!("{text}\n[descriptions]\ndaemon = \"daemon-board.toml\"\n"),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("descriptions.daemon"), "{err}");

    // There: one file, installed where the component says.
    // A board's partitions replace its family's, so it restates the
    // bootloader area and the environment partition beside its own.
    std::fs::write(board_dir.join("daemon-board.toml"), "id = \"zero-3e\"\n").expect("write");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for line in [
        "zero-3e-demo.usb-gadget-network.description.daemon  gaia.source.input",
        "zero-3e-demo.usb-gadget-network.description.daemon.tree -> zero-3e-demo.usb-gadget-network.place1.from",
        "/etc/daemon/board.toml",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }

    // A description is named by a component, not by the board itself.
    edit(
        &board,
        "ROCKCHIP_TPL = { source = \"rkbin\", path = \"bin/rk35/rk3566_ddr_1056MHz_v1.23.bin\" }",
        "ROCKCHIP_TPL = { description = \"daemon\" }",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(
            "a board description is named by a component's install entry, not by the board"
        ),
        "{err}"
    );
}

/// A component generates files from the board's description with a tool
/// built from one of its sources: the plan has the tool's build for the
/// build machine, the run and the install, and nothing is built or run to
/// find what is wrong with it.
#[test]
fn a_component_generates_from_the_boards_description() {
    let dir = project();
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    let component = dir
        .path()
        .join("examples/components/hello-rust/component.toml");
    let block = "[generate]\ntool = { source = \"src\", package = \"hello-rust\" }\ndescription = \"daemon\"\nargs = [\"tree\", \"--socs\", \"@source@/socs\", \"@description@\", \"-o\", \"@out@/board.dts\", \"--modprobe\", \"@out@/modprobe.conf\"]\noutputs = [\"board.dts\", \"modprobe.conf\"]\n\n[[install]]\nfrom = { generated = \"modprobe.conf\" }\nto = \"/etc/modprobe.d/board.conf\"\nmode = \"0644\"\n";
    let original = std::fs::read_to_string(&component).expect("read");
    std::fs::write(&component, format!("{original}\n{block}")).expect("write");

    // The board states no such description: an error at the generator.
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    println!("{err}");
    assert!(err.contains("generate.description"), "{err}");
    assert!(
        err.contains(
            "hello-rust generates from the board's description `daemon`, and the board zero-3e"
        ),
        "{err}"
    );

    let text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        format!("{text}\n[descriptions]\ndaemon = \"daemon-board.toml\"\n"),
    )
    .expect("write");
    std::fs::write(board_dir.join("daemon-board.toml"), "id = \"zero-3e\"\n").expect("write");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    // The step list's columns are as wide as its longest name: compared
    // with runs of spaces as one.
    let text = String::from_utf8_lossy(&out.stdout)
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for line in [
        // The tool, built as any Rust component is, and its crates.
        "hello-rust.tool gaia.build.rust",
        "hello-rust.tool.vendor gaia.build.rust.vendor",
        "hello-rust.tool.vendor.vendor -> hello-rust.tool.vendor",
        // The run: the tool, its source, the board's description.
        "zero-3e-demo.hello-rust.generate gaia.generate",
        "hello-rust.tool.tree -> zero-3e-demo.hello-rust.generate.tool",
        "hello-rust.src.tree -> zero-3e-demo.hello-rust.generate.source",
        "zero-3e-demo.hello-rust.description.daemon.tree -> zero-3e-demo.hello-rust.generate.description",
        // It runs in the image it was built in.
        "hello-rust.root.rootfs -> hello-rust.tool.root",
        "hello-rust.root.rootfs -> zero-3e-demo.hello-rust.generate.root",
        // A generated file, installed.
        "zero-3e-demo.hello-rust.generate.tree -> zero-3e-demo.hello-rust.place",
        "/etc/modprobe.d/board.conf",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let find = |label: &str| {
        nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"))
    };
    let tool = find("hello-rust.tool");
    // For the build machine, not the board, and tuned for no CPU.
    let triple = tool["consts"]["triple"]["value"].as_str().expect("triple");
    assert!(triple.ends_with("-unknown-linux-gnu"), "{triple}");
    assert!(triple.starts_with(std::env::consts::ARCH), "{triple}");
    assert_eq!(tool["consts"]["cpu"]["value"], "");
    // The component's own build is still the board's.
    assert_eq!(
        find("hello-rust.build")["consts"]["triple"]["value"],
        "aarch64-unknown-linux-musl"
    );
    let run = find("zero-3e-demo.hello-rust.generate");
    assert_eq!(run["consts"]["program"]["value"], "bin/hello-rust");
    assert_eq!(run["consts"]["description_name"]["value"], "daemon");
    assert_eq!(
        run["consts"]["outputs"]["value"],
        "[\"board.dts\",\"modprobe.conf\"]"
    );

    // What a plan refuses, each at its key.
    let cases = [
        (
            "\"@source@/socs\"",
            "\"@sources@/socs\"",
            "generate.args[2]",
            "names @sources@; the names are @source@, @description@, @out@, @slot@",
        ),
        (
            "from = { generated = \"modprobe.conf\" }",
            "from = { generated = \"udev.rules\" }",
            ".from.generated",
            "`udev.rules` is in no declared output; [generate] declares board.dts, modprobe.conf",
        ),
        (
            "tool = { source = \"src\"",
            "tool = { source = \"lemnos\"",
            "generate.tool.source",
            "no source named `lemnos`",
        ),
        (
            "\"@out@/board.dts\"",
            "\"@out@/@slot@.dts\"",
            "generate.args",
            "names @slot@, and the image zero-3e-demo sets no `slot` in its settings",
        ),
        (
            "outputs = [\"board.dts\", \"modprobe.conf\"]",
            "outputs = [\"boot/board.dts\", \"modprobe.conf\"]",
            "generate.outputs[0]",
            "is not a name at the top of the output directory",
        ),
        (
            "\"@out@/board.dts\"",
            "\"@out@/@medium@.dts\"",
            "generate.args",
            "names @medium@, and the board zero-3e states no `[flash] medium`",
        ),
    ];
    for (from, to, key, message) in cases {
        std::fs::write(
            &component,
            format!("{original}\n{}", block.replace(from, to)),
        )
        .expect("write");
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2), "{to}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(key), "{to}: {err}");
        assert!(err.contains(message), "{to}: {err}");
    }
}

/// The build machine's mkfs.erofs makes an image with an OS when it meets the
/// floor: the plan adds no host erofs-utils to the OS config, and a
/// compression that tool writes is accepted (zstd, which Buildroot's tool does
/// not write).
#[test]
fn the_build_machines_erofs_makes_the_image_and_no_host_erofs_is_built() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("erofs   zero-3e-demo::erofs: /usr/bin/mkfs.erofs makes the image"),
        "{text}"
    );
    assert!(!text.contains("gaia.erofs-host"), "{text}");
    assert!(!text.contains("BR2_PACKAGE_HOST_EROFS_UTILS"), "{text}");

    edit(
        &product,
        "id = \"zero-3e-demo\"",
        "id = \"zero-3e-demo\"\ncompression = \"zstd\"",
    );
    let out = plan(dir.path(), &[]);
    assert!(
        out.status.success(),
        "zstd is written by the machine's tool"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("makes the image"),
        "zstd is made with the machine's tool"
    );
}

/// The setting forces Buildroot's tool: the OS config gets the host line
/// from Gaia, the plan says why, and a compression Buildroot's tool does not
/// write is refused at plan time. An unknown setting fails the plan.
#[test]
fn the_setting_forces_buildroots_tool_with_its_line_and_its_compressions() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let out = plan_env(dir.path(), &[], &[("GAIA_EROFS_TOOL", "buildroot")]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("erofs   zero-3e-demo::erofs: Buildroot's host erofs-utils makes the image, fallback: GAIA_EROFS_TOOL=buildroot"),
        "{text}"
    );
    assert!(text.contains("[gaia.erofs-host]"), "{text}");
    assert!(text.contains("BR2_PACKAGE_HOST_EROFS_UTILS=y"), "{text}");

    edit(
        &product,
        "id = \"zero-3e-demo\"",
        "id = \"zero-3e-demo\"\ncompression = \"zstd\"",
    );
    let out = plan_env(dir.path(), &[], &[("GAIA_EROFS_TOOL", "buildroot")]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("images[0].settings.compression"), "{err}");
    assert!(
        err.contains("sets erofs compression `zstd`, and its EROFS is made with Buildroot's host erofs-utils (GAIA_EROFS_TOOL=buildroot), which writes lz4, lz4hc, lzma"),
        "{err}"
    );

    let out = plan_env(dir.path(), &[], &[("GAIA_EROFS_TOOL", "host")]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("GAIA_EROFS_TOOL is `host`"), "{err}");
}

/// With no mkfs.erofs on the machine, an image with an OS falls back to
/// Buildroot's tool, with the reason in the plan.
#[test]
fn no_machine_tool_falls_back_to_buildroots_with_the_reason() {
    let dir = project();
    let out = plan(
        dir.path(),
        &["--tool", "mkfs_erofs=/nonexistent/mkfs.erofs"],
    );
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("erofs   zero-3e-demo::erofs: Buildroot's host erofs-utils makes the image, fallback: /nonexistent/mkfs.erofs --version:"),
        "{text}"
    );
    assert!(text.contains("[gaia.erofs-host]"), "{text}");
}

/// A recipe has the generator's tool write a file that holds the whole
/// slot: the tool again, with the payload, the root image, its verity table
/// and the image's product and version, and a signing key the build names.
#[test]
fn a_recipe_has_the_generators_tool_write_a_bundle() {
    let dir = project();
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let component = dir
        .path()
        .join("examples/components/hello-rust/component.toml");
    std::fs::write(
        dir.path().join("recipes/bundle-test.toml"),
        r#"version = 1
name = "bundle-test"
description = "A slot and the bundle the generator's tool writes of it."

[stages]
erofs = "gaia.fs.erofs"
verity = "gaia.verity"
as_kernel = "gaia.tree.role"
bundle = "gaia.generate.image"
data = "gaia.generate.tree"

[[connects]]
from = "bundle.image"
to = "data.bundle"

[[connects]]
from = "as_kernel.tree"
to = "data.payload"

[[connects]]
from = "erofs.image"
to = "verity.image"

[[connects]]
from = "verity.image"
to = "bundle.rootfs"

[[connects]]
from = "verity.table"
to = "bundle.table"

[[connects]]
from = "as_kernel.tree"
to = "bundle.payload"

[consts]
"as_kernel.role" = "kernel"
"bundle.size" = 0
"data.size" = 0
"erofs.compression" = "lzma"
"erofs.level" = 0

[inputs]
system = ["erofs.tree"]
kernel = ["as_kernel.from"]
kernel-build = ["erofs.kernel"]
host-tools = ["erofs.tools"]
generator-bundle = ["bundle.runs"]
generator-data = ["data.runs"]

[outputs]
bundle = "bundle.image"
data = "data.tree"

[parameters.slot]
type = "string"
description = "The slot's id."
sets = ["bundle.slot", "data.slot"]

[parameters.device]
type = "string"
description = "Where the slot is read from."
sets = ["verity.device"]

[parameters.product]
type = "string"
description = "The product's name, for the bundle."
sets = ["bundle.product"]

[parameters.version]
type = "string"
description = "The product's version, for the bundle."
sets = ["bundle.version"]

[parameters.sign_key_env]
type = "string"
default = ""
description = "The environment variable that names the signing key's file; empty for an unsigned bundle."
sets = ["bundle.key_env"]

[parameters.sign_key_id]
type = "string"
default = ""
description = "What identifies the signing key: its public key or id."
sets = ["bundle.key_id"]
"#,
    )
    .expect("recipe");
    let block = "[generate]\ntool = { source = \"src\", package = \"hello-rust\" }\ndescription = \"daemon\"\nargs = [\"tree\", \"@description@\", \"@out@\"]\noutputs = [\"overlay.dts\"]\n\n[generate.bundle]\nargs = [\"bundle\", \"--slot\", \"@slot@\", \"--payload\", \"@payload@\", \"--rootfs\", \"@rootfs@\", \"--verity-table\", \"@verity-table@\", \"--product\", \"@product@\", \"--version\", \"@version@\", \"--medium\", \"@medium@\", \"--out\", \"@out@\"]\nsignature = \"lemnos-slot-bundle\"\nverify = [\"bundle\", \"--verify\", \"@out@\"]\n\n[generate.data]\nargs = [\"data-partition\", \"--install\", \"@bundle@\", \"--out\", \"@out@\"]\nverify = [\"data-partition\", \"--verify\", \"@out@\"]\n";
    let original = std::fs::read_to_string(&component).expect("read");
    std::fs::write(&component, format!("{original}\n{block}")).expect("write");
    let text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        format!("{text}\n[descriptions]\ndaemon = \"daemon-board.toml\"\n"),
    )
    .expect("write");
    // The bundle's run names @medium@: the board says what it is written to.
    edit(
        &board,
        "[flash.files]",
        "[flash]\nmedium = \"emmc\"\n\n[flash.files]",
    );
    std::fs::write(board_dir.join("daemon-board.toml"), "id = \"zero-3e\"\n").expect("write");
    edit(
        &product,
        "recipe = \"sd-image\"",
        "recipe = \"bundle-test\"",
    );
    // bundle-test gives no image a budget could hold.
    edit(&product, "budget = \"1G\"\n", "");
    edit(
        &product,
        "id = \"zero-3e-demo\"",
        "slot = \"base\"\ndevice = \"/dev/mmcblk0p3\"\nproduct = \"demo\"\nversion = \"1.2.3\"\nsign_key_env = \"DEMO_SIGNING_KEY\"\nsign_key_id = \"ed25519:abc\"",
    );

    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = String::from_utf8_lossy(&out.stdout)
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for line in [
        "zero-3e-demo::verity.image -> zero-3e-demo::bundle.rootfs",
        "zero-3e-demo::verity.table -> zero-3e-demo::bundle.table",
        "zero-3e-demo::as_kernel.tree -> zero-3e-demo::bundle.payload",
        "hello-rust.tool.tree -> zero-3e-demo::bundle.tool",
        "hello-rust.root.rootfs -> zero-3e-demo::bundle.root",
        "zero-3e-demo.hello-rust.description.daemon.tree -> zero-3e-demo::bundle.description",
        "zero-3e-demo::bundle.image -> host.zero-3e-demo.bundle",
        // The same tool installs the bundle into a directory: the data
        // partition's contents.
        "zero-3e-demo::bundle.image -> zero-3e-demo::data.bundle",
        "hello-rust.tool.tree -> zero-3e-demo::data.tool",
        "zero-3e-demo::data.tree -> host.zero-3e-demo.data",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let bundle = &nodes
        .iter()
        .find(|n| n["label"] == "zero-3e-demo::bundle")
        .expect("the bundle stage")["consts"];
    assert_eq!(bundle["slot"]["value"], "base");
    assert_eq!(bundle["medium"]["value"], "emmc");
    assert_eq!(bundle["product"]["value"], "demo");
    assert_eq!(bundle["version"]["value"], "1.2.3");
    // The variable's name and the key's identity: never a key.
    assert_eq!(bundle["key_env"]["value"], "DEMO_SIGNING_KEY");
    assert_eq!(bundle["key_id"]["value"], "ed25519:abc");
    let runs: serde_json::Value =
        serde_json::from_str(bundle["runs"]["value"].as_str().expect("runs")).expect("json");
    assert_eq!(runs["signature"], "lemnos-slot-bundle");
    assert_eq!(runs["args"][0], "bundle");

    // A name no run may hold, and a component that says nothing of a bundle.
    std::fs::write(
        &component,
        format!(
            "{original}\n{}",
            block.replace(
                "\"--out\", \"@out@\"]\nsignature",
                "\"--out\", \"@out@\", \"@keyz@\"]\nsignature"
            )
        ),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("generate.bundle.args[17]"), "{err}");
    assert!(err.contains("names @keyz@"), "{err}");
    // A key is never given to a run: `key_args`, and `@key@` in any run,
    // are refused by name.
    std::fs::write(
        &component,
        format!(
            "{original}\n{}",
            block.replace(
                "signature = \"lemnos-slot-bundle\"",
                "key_args = [\"--key-file\", \"@key@\"]"
            )
        ),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("generate.bundle.key_args"), "{err}");
    assert!(
        err.contains("a signing key never enters the build's sandbox"),
        "{err}"
    );
    std::fs::write(
        &component,
        format!(
            "{original}\n{}",
            block.replace(
                "\"--out\", \"@out@\"]\nsignature",
                "\"--out\", \"@out@\", \"--key-file\", \"@key@\"]\nsignature"
            )
        ),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("names @key@"), "{err}");
    std::fs::write(
        &component,
        format!(
            "{original}\n{}",
            block.replace(
                "signature = \"lemnos-slot-bundle\"",
                "signature = \"minisign\""
            )
        ),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("generate.bundle.signature"), "{err}");
    let cut = block
        .split("\n[generate.bundle]")
        .next()
        .expect("the block");
    std::fs::write(&component, format!("{original}\n{cut}\n")).expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("recipe bundle-test has hello-rust's tool write a bundle; the component states no [generate.bundle]"),
        "{err}"
    );
    // And of the data partition's contents.
    let cut = block.split("\n[generate.data]").next().expect("the block");
    std::fs::write(&component, format!("{original}\n{cut}\n")).expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("recipe bundle-test has hello-rust's tool write a data partition's contents; the component states no [generate.data]"),
        "{err}"
    );
    let no_out = block.replace(
        "\"--install\", \"@bundle@\", \"--out\", \"@out@\"]",
        "\"--install\", \"@bundle@\"]",
    );
    std::fs::write(&component, format!("{original}\n{no_out}")).expect("write");
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("no argument names @out@, the directory the tool writes"),
        "{err}"
    );
}

/// The form of the kernel image is the board's to state: the kernel's build
/// then makes that form, for every product on the board.
#[test]
fn a_board_states_the_form_of_its_kernel_image() {
    let dir = project();
    let board = dir.path().join("examples/boards/zero-3e/board.toml");
    // Unset: nothing is said, and Buildroot makes the architecture's own.
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("BR2_LINUX_KERNEL_IMAGE"));

    edit(&board, "[kernel]\n", "[kernel]\nimage = \"Image.gz\"\n");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("BR2_LINUX_KERNEL_IMAGEGZ=y"), "{text}");

    edit(&board, "image = \"Image.gz\"", "image = \"Image.zst\"");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("kernel.image"), "{err}");
    assert!(
        err.contains("`Image.zst` is not a kernel image form; the forms are Image, Image.gz, zImage, uImage, bzImage, vmlinux"),
        "{err}"
    );
}

/// A board's kernel toolchain is stated once, in the board or its family:
/// `llvm` builds the kernel with LLVM and Rust (`BR2_LINUX_KERNEL_LLVM`),
/// `gcc` or nothing with the toolchain's gcc, and a board's word replaces
/// its family's. Any other word is refused, by name.
#[test]
fn a_board_states_its_kernel_toolchain_once() {
    let dir = project();
    let board = dir.path().join("examples/boards/zero-3e/board.toml");
    let family = dir.path().join("examples/boards/rk35xx/family.toml");
    let line = "BR2_LINUX_KERNEL_LLVM=y";
    // Unset: gcc, and nothing is said.
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains(line));

    // The family says llvm: the board, which says nothing, takes it.
    edit(&family, "[kernel]\n", "[kernel]\ntoolchain = \"llvm\"\n");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(squeezed(&text).contains(&squeezed(line)), "{text}");

    // The board says gcc: its word replaces the family's.
    edit(&board, "[kernel]\n", "[kernel]\ntoolchain = \"gcc\"\n");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains(line));

    edit(&board, "toolchain = \"gcc\"", "toolchain = \"clang\"");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("kernel.toolchain"), "{err}");
    assert!(
        err.contains("`clang` is not a kernel toolchain; the toolchains are gcc, llvm"),
        "{err}"
    );
}

/// An image that names an initramfs with a recipe that takes none would
/// ship those components in no output: refused, by name.
#[test]
fn an_initramfs_for_a_recipe_that_takes_none_is_refused() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    edit(
        &product,
        "components = [\"usb-gadget-network\", \"extlinux\", \"hello-rust\"]",
        "components = [\"usb-gadget-network\", \"hello-rust\"]\ninitramfs = [\"extlinux\"]",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("images[0].initramfs"), "{err}");
    assert!(
        err.contains(
            "names `initramfs` (extlinux), and its recipe sd-image takes none of it (a recipe takes it as its input initramfs): it would be in no output"
        ),
        "{err}"
    );
}

/// The same for every key an image names things under for its recipe: data
/// for a recipe that takes no data, components and an OS for a recipe that
/// takes only data.
#[test]
fn what_an_image_names_and_its_recipe_does_not_take_is_refused() {
    let dir = project();
    // A data component gives its build alone: hello-rust, with no install.
    without_install(dir.path());
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    edit(
        &product,
        "recipe = \"sd-image\"",
        "data = [\"hello-rust\"]\nrecipe = \"slot\"",
    );
    edit(&product, "id = \"zero-3e-demo\"", "device = \"/dev/x\"");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("images[0].data"), "{err}");
    assert!(
        err.contains("names `data` (hello-rust), and its recipe slot takes none of it"),
        "{err}"
    );
    // A recipe that takes only data: the components and the OS are in no output.
    edit(&product, "recipe = \"slot\"", "recipe = \"data-ext4\"");
    edit(&product, "device = \"/dev/x\"", "");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("images[0].components"), "{err}");
    assert!(
        err.contains("its recipe data-ext4 takes none of it (a recipe takes it as its input build, system, source, installed)"),
        "{err}"
    );
}

/// `rpi-ramdisk-boot`: the image's whole tree as the initramfs, the kernel
/// build's kernel and the device trees the product names, with the
/// product's config.txt and cmdline.txt, in a FAT16 boot.img; the output is
/// that image beside the outer config.txt.
#[test]
fn a_ramdisk_boot_takes_the_kernel_the_tree_and_the_named_device_trees() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    edit(
        &product,
        "recipe = \"sd-image\"",
        "recipe = \"rpi-ramdisk-boot\"",
    );
    edit(
        &product,
        "id = \"zero-3e-demo\"",
        "device_trees = \"board.dtb gadget.dtbo=overlays/gadget.dtbo\"\nconfig = \"kernel=kernel8.img\\ninitramfs initramfs.cpio followkernel\\n\"\ncmdline = \"rdinit=/init\"",
    );
    let out = plan(
        dir.path(),
        &[
            "--tool",
            "mformat=/opt/tools/mformat",
            "--tool",
            "mcopy=/opt/tools/mcopy",
        ],
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = String::from_utf8_lossy(&out.stdout)
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for line in [
        "zero-3e-demo.rootfs.runtime-libs.tree -> zero-3e-demo::initramfs.tree",
        "zero-3e-demo.kernel.kernel -> zero-3e-demo::kernel.from",
        "zero-3e-demo::kernel.tree -> zero-3e-demo::cpio.tree",
        "zero-3e-demo::initramfs.archive -> zero-3e-demo::compress.artifact",
        "zero-3e-demo::compress.compressed -> zero-3e-demo::cpio.from",
        "zero-3e-demo.kernel.device_trees -> zero-3e-demo::device_trees.from",
        "zero-3e-demo::cpio.tree -> zero-3e-demo::device_trees.tree",
        "zero-3e-demo::device_trees.tree -> zero-3e-demo::config.tree",
        "zero-3e-demo::config.tree -> zero-3e-demo::cmdline.tree",
        "zero-3e-demo::cmdline.tree -> zero-3e-demo::fat.tree",
        "zero-3e-demo::outer.tree -> zero-3e-demo::serve.tree",
        "zero-3e-demo::fat.image -> zero-3e-demo::serve.file",
        "zero-3e-demo::serve.tree -> host.zero-3e-demo.boot",
        // The product's budget holds the boot image, which goes on unchanged.
        "zero-3e-demo::fat.image -> zero-3e-demo.budget.image",
        "zero-3e-demo.budget.image -> host.zero-3e-demo.boot-image",
        // boot.img's mtools.
        "tool mformat = /opt/tools/mformat",
        "tool mcopy = /opt/tools/mcopy",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    // With no --tool, mtools are looked up on PATH, as mke2fs is.
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).expect("mkdir");
    for tool in ["mformat", "mcopy"] {
        std::fs::write(bin.join(tool), "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(
            bin.join(tool),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .expect("chmod");
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let looked_up = plan_env(dir.path(), &[], &[("PATH", path.as_str())]);
    let err = String::from_utf8_lossy(&looked_up.stderr);
    assert!(looked_up.status.success(), "{err}");
    let found = String::from_utf8_lossy(&looked_up.stdout)
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for tool in ["mformat", "mcopy"] {
        let line = format!("tool {tool} = {}", bin.join(tool).display());
        assert!(
            found.contains(&line),
            "the plan has no line {line:?}\n{found}"
        );
    }
    // What the firmware is proven to read: the outer config.txt with
    // boot_ramdisk=1 alone, beside boot.img, a FAT16 image with the
    // kernel, the initramfs and the product's two files by their names.
    let json = plan(
        dir.path(),
        &[
            "--tool",
            "mformat=/opt/tools/mformat",
            "--tool",
            "mcopy=/opt/tools/mcopy",
            "--json",
        ],
    );
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let consts = |label: &str| {
        &nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"))["consts"]
    };
    let value = |label: &str, port: &str| consts(label)[port]["value"].clone();
    assert_eq!(value("zero-3e-demo::outer", "path"), "config.txt");
    assert_eq!(value("zero-3e-demo::outer", "text"), "boot_ramdisk=1\n");
    assert_eq!(value("zero-3e-demo::serve", "path"), "boot.img");
    assert_eq!(value("zero-3e-demo::fat", "fat_size"), 16);
    assert_eq!(value("zero-3e-demo::fat", "size"), 0);
    assert_eq!(value("zero-3e-demo::kernel", "role"), "kernel8.img");
    assert_eq!(value("zero-3e-demo::compress", "level"), 19);
    assert_eq!(value("zero-3e-demo::compress", "threads"), 0);
    assert_eq!(value("zero-3e-demo::cpio", "role"), "initramfs.cpio");
    assert_eq!(value("zero-3e-demo::config", "path"), "config.txt");
    assert_eq!(
        value("zero-3e-demo::config", "text"),
        "kernel=kernel8.img\ninitramfs initramfs.cpio followkernel\n"
    );
    assert_eq!(value("zero-3e-demo::cmdline", "path"), "cmdline.txt");
    assert_eq!(value("zero-3e-demo::cmdline", "text"), "rdinit=/init");
    assert_eq!(
        value("zero-3e-demo::device_trees", "files"),
        "board.dtb gadget.dtbo=overlays/gadget.dtbo"
    );
}

/// A recipe takes what the image's generator wrote by role, the board's
/// base command line and the OS build's host tools: no file name of the
/// generator's is in the recipe or the product.
#[test]
fn a_recipe_takes_the_generators_files_by_role() {
    let dir = project();
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let component = dir
        .path()
        .join("examples/components/hello-rust/component.toml");
    let block = "[generate]\ntool = { source = \"src\", package = \"hello-rust\" }\ndescription = \"daemon\"\nargs = [\"tree\", \"@description@\", \"--slot\", \"@slot@\", \"@out@\"]\noutputs = [\"overlay.dts\", \"words\", \"manifest-boot.json\"]\n\n[generate.provides]\nboard-overlay = \"overlay.dts\"\nmanifest-boot = \"manifest-boot.json\"\ncmdline = \"words/cmdline.txt\"\ncmdline-slot = \"words/slot.txt\"\n\n[generate.image]\nfit = [\"part\", \"--min-size\", \"--payload\", \"@payload@\"]\nargs = [\"part\", \"@description@\", \"--slot\", \"@slot@\", \"--payload\", \"@payload@\", \"--size\", \"@size@\", \"--out\", \"@out@\"]\nverify = [\"part\", \"--verify\", \"@out@\", \"--merge\", \"@tool:merge@\"]\ntools = { merge = \"hello-rust:bin/hello-rust\" }\n\n[generate.bundle]\nargs = [\"bundle\", \"--payload\", \"@payload@\", \"--rootfs\", \"@rootfs@\", \"--verity-table\", \"@verity-table@\", \"--product\", \"@product@\", \"--version\", \"@version@\", \"--payload-out\", \"@payload-out@\", \"--out\", \"@out@\"]\nsignature = \"lemnos-slot-bundle\"\nverify = [\"bundle\", \"--verify\", \"@out@\"]\nverify_key_args = [\"--pubkey\", \"@pubkey@\"]\n";
    let original = std::fs::read_to_string(&component).expect("read");
    std::fs::write(&component, format!("{original}\n{block}")).expect("write");
    let text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        format!("{text}\n[descriptions]\ndaemon = \"daemon-board.toml\"\n"),
    )
    .expect("write");
    std::fs::write(board_dir.join("daemon-board.toml"), "id = \"zero-3e\"\n").expect("write");
    edit(
        &board,
        "[kernel]\n",
        "[kernel]\ncmdline = \"console=ttyS2,1500000 rootwait\"\n",
    );
    edit(&product, "recipe = \"sd-image\"", "recipe = \"slot-boot\"");
    // One component goes in the initramfs, not the root filesystem.
    edit(
        &product,
        "components = [\"usb-gadget-network\", \"extlinux\", \"hello-rust\"]",
        "components = [\"usb-gadget-network\", \"hello-rust\"]\ninitramfs = [\"extlinux\"]",
    );
    edit(
        &product,
        "id = \"zero-3e-demo\"",
        "slot = \"base\"\ndevice = \"/dev/mmcblk0p3\"\nboot_size = 67108864\nproduct = \"demo\"\nversion = \"1.2.3\"",
    );

    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = String::from_utf8_lossy(&out.stdout)
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for line in [
        "zero-3e-demo.hello-rust.generate.tree -> zero-3e-demo::overlay.source",
        "zero-3e-demo.hello-rust.generate.tree -> zero-3e-demo::cmdline.generated",
        "hello-rust.src.tree -> zero-3e-demo::overlay.contract",
        "zero-3e-demo.host-tools.seed -> zero-3e-demo::overlay.tools",
        "zero-3e-demo::verity.table -> zero-3e-demo::cmdline.table",
        // The initramfs: its component's files, merged apart from the root.
        "zero-3e-demo.extlinux-zero-3e.place0.layer -> zero-3e-demo.initramfs.layers0",
        "zero-3e-demo.initramfs.tree -> zero-3e-demo::initramfs.tree",
        // The boot files together, each under the name of what it is.
        "zero-3e-demo.kernel.kernel -> zero-3e-demo::as_kernel.from",
        "zero-3e-demo.kernel.device_trees -> zero-3e-demo::as_device_tree.from",
        // The device trees and overlays, the runs' @firmware@.
        "zero-3e-demo.kernel.device_trees -> zero-3e-demo::boot.firmware",
        "zero-3e-demo.kernel.device_trees -> zero-3e-demo::bundle.firmware",
        "zero-3e-demo::initramfs.archive -> zero-3e-demo::as_initramfs.from",
        "zero-3e-demo::cmdline.cmdline -> zero-3e-demo::as_cmdline.from",
        "zero-3e-demo::overlay.overlay -> zero-3e-demo::as_overlay.from",
        // The generator's tool again: the bundle from the payload, the
        // root image and its table; then the boot partition from the
        // payload as the bundle has it, which is also what the image gives.
        "zero-3e-demo::as_overlay.tree -> zero-3e-demo::bundle.payload",
        "zero-3e-demo::verity.image -> zero-3e-demo::bundle.rootfs",
        "zero-3e-demo::verity.table -> zero-3e-demo::bundle.table",
        "zero-3e-demo::bundle.payload -> zero-3e-demo::boot.payload",
        "zero-3e-demo::bundle.payload -> host.zero-3e-demo.payload",
        "zero-3e-demo::bundle.image -> host.zero-3e-demo.bundle",
        "hello-rust.tool.tree -> zero-3e-demo::boot.tool",
        "hello-rust.root.rootfs -> zero-3e-demo::boot.root",
        "hello-rust.src.tree -> zero-3e-demo::boot.source",
        // The program a boot run names as @tool:merge@: the build of the
        // product's component it maps to.
        "hello-rust.build.tree -> zero-3e-demo::boot.tools0",
        "zero-3e-demo.hello-rust.description.daemon.tree -> zero-3e-demo::boot.description",
        "zero-3e-demo::boot.image -> host.zero-3e-demo.boot",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    assert!(
        !text.contains("zero-3e-demo.extlinux-zero-3e.place0.layer -> zero-3e-demo.rootfs"),
        "the initramfs's component is in the root filesystem too\n{text}"
    );
    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let consts = |label: &str| {
        &nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"))["consts"]
    };
    let overlay = consts("zero-3e-demo::overlay");
    assert_eq!(overlay["source_path"]["value"], "overlay.dts");
    assert_eq!(overlay["stated_path"]["value"], "manifest-boot.json");
    assert_eq!(
        overlay["contract_path"]["value"],
        "contracts/overlay-dtc.toml"
    );
    let name = overlay["base_name"]["value"].as_str().expect("a name");
    assert!(name.ends_with(".dtb") && !name.contains('/'), "{name}");
    assert_eq!(
        consts("zero-3e-demo::as_device_tree")["path"]["value"],
        overlay["base_name"]["value"],
        "the device tree placed is the one the overlay was proven on"
    );
    assert_eq!(
        consts("zero-3e-demo::as_overlay")["role"]["value"],
        "board-overlay"
    );
    let boot = consts("zero-3e-demo::boot");
    assert_eq!(boot["program"]["value"], "bin/hello-rust");
    assert_eq!(boot["description_name"]["value"], "daemon");
    assert_eq!(boot["slot"]["value"], "base");
    assert_eq!(boot["size"]["value"], 67_108_864);
    let runs: serde_json::Value =
        serde_json::from_str(boot["runs"]["value"].as_str().expect("runs")).expect("json");
    assert_eq!(runs["verify"][1], "--verify");
    // Another component's program, by name: its build, and its path there.
    assert_eq!(runs["tools"]["merge"], "bin/hello-rust");
    assert_eq!(boot["tool_names"]["value"], "merge");
    assert_eq!(runs["args"][9], "@out@");
    let cmdline = consts("zero-3e-demo::cmdline");
    assert_eq!(cmdline["base"]["value"], "console=ttyS2,1500000 rootwait");
    assert_eq!(cmdline["words_path"]["value"], "words/cmdline.txt");
    assert_eq!(cmdline["slot_path"]["value"], "words/slot.txt");
    assert_eq!(cmdline["slot"]["value"], "base");
    // The generator is run for the same slot.
    assert_eq!(
        consts("zero-3e-demo.hello-rust.generate")["slot"]["value"],
        "base"
    );

    // A kernel contract on the initramfs's component is checked nowhere:
    // refused, not dropped.
    let extlinux = dir
        .path()
        .join("examples/components/extlinux-zero-3e/component.toml");
    let before = std::fs::read_to_string(&extlinux).expect("read");
    std::fs::write(
        &extlinux,
        format!(
            "{before}\n[sources.files]\npath = \"files\"\n\n[requires]\nkernel_contract = {{ source = \"files\", path = \"extlinux.conf\" }}\n"
        ),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("images[0].initramfs"), "{err}");
    assert!(
        err.contains("checks no kernel contract of an initramfs component, so extlinux's requires.kernel_contract would be dropped"),
        "{err}"
    );
    std::fs::write(&extlinux, before).expect("write");

    // What a plan refuses, each at its key.
    let cases = [
        (
            "cmdline-slot = \"words/slot.txt\"\n",
            "",
            "generate.provides",
            "recipe slot-boot takes the generated file of the role `cmdline-slot`; hello-rust provides board-overlay, cmdline, manifest-boot",
        ),
        (
            "cmdline = \"words/cmdline.txt\"",
            "cmdline = \"other/cmdline.txt\"",
            "generate.provides.cmdline",
            "`other/cmdline.txt` is in no declared output; [generate] declares overlay.dts, words, manifest-boot.json",
        ),
        (
            "\"--payload\", \"@payload@\", \"--size\"",
            "\"--payload\", \"@payloads@\", \"--size\"",
            "generate.image.args[5]",
            "names @payloads@; the names are @source@, @description@, @payload@, @slot@, @size@, @out@",
        ),
        (
            "\"--out\", \"@out@\"]",
            "\"--out\"]",
            "generate.image.args",
            "no argument names @out@, the file the tool writes",
        ),
        (
            "\"hello-rust:bin/hello-rust\"",
            "\"nope:bin/nope\"",
            "generate.image.tools.merge",
            "the product has no component `nope`",
        ),
        (
            "board-overlay = ",
            "Board_Overlay = ",
            "generate.provides.Board_Overlay",
            "a role is lowercase letters, digits and `-`",
        ),
    ];
    for (from, to, key, message) in cases {
        std::fs::write(
            &component,
            format!("{original}\n{}", block.replace(from, to)),
        )
        .expect("write");
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2), "{to}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(key), "{to}: {err}");
        assert!(err.contains(message), "{to}: {err}");
    }
    // The recipe has the generator's tool write an image, and the component
    // says nothing of how.
    let (before, after) = block
        .split_once("\n[generate.image]")
        .expect("the image block");
    let bundle = after
        .split_once("\n[generate.bundle]")
        .expect("the bundle block")
        .1;
    std::fs::write(
        &component,
        format!("{original}\n{before}\n[generate.bundle]{bundle}\n"),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("generate.image"), "{err}");
    assert!(
        err.contains("recipe slot-boot has hello-rust's tool write an image; the component states no [generate.image]"),
        "{err}"
    );
    // The same for the bundle.
    let cut = block
        .split("\n[generate.bundle]")
        .next()
        .expect("the block");
    std::fs::write(&component, format!("{original}\n{cut}\n")).expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("recipe slot-boot has hello-rust's tool write a bundle; the component states no [generate.bundle]"),
        "{err}"
    );
    // A component in both trees, and a recipe that takes an initramfs from
    // an image that names none.
    std::fs::write(&component, format!("{original}\n{block}")).expect("write");
    edit(
        &product,
        "initramfs = [\"extlinux\"]",
        "initramfs = [\"hello-rust\"]",
    );
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("images[0].initramfs[0]"), "{err}");
    assert!(err.contains("`hello-rust` is in `components` too"), "{err}");
    edit(&product, "initramfs = [\"hello-rust\"]\n", "");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("recipe slot-boot takes the image's initramfs tree; this image names no components under `initramfs`"),
        "{err}"
    );
    edit(
        &product,
        "components = [\"usb-gadget-network\", \"hello-rust\"]",
        "components = [\"usb-gadget-network\", \"hello-rust\"]\ninitramfs = [\"extlinux\"]",
    );
    // No generator in the image at all.
    std::fs::write(&component, &original).expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("from the image's one component with a [generate]; this image has 0"),
        "{err}"
    );
    // A command line of two lines.
    edit(&board, "1500000 rootwait\"", "1500000\\nrootwait\"");
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("kernel.cmdline"), "{err}");
    assert!(err.contains("more than one line"), "{err}");
}

/// A board whose kernel starts from a complete configuration, a saved
/// `.config`, in place of a defconfig.
#[test]
fn a_boards_kernel_starts_from_a_complete_configuration() {
    let dir = project();
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    edit(
        &board,
        "device_tree_dir = \"assets/dts\"",
        "device_tree_dir = \"assets/dts\"\nconfig = \"saved.config\"",
    );
    // The family states a defconfig: two starting points.
    std::fs::write(board_dir.join("saved.config"), "CONFIG_X=y\n").expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("kernel.config"), "{err}");
    assert!(err.contains("two starting points"), "{err}");

    let family = dir.path().join("examples/boards/rk35xx/family.toml");
    let text = std::fs::read_to_string(&family).expect("read");
    let without: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("defconfig ="))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_ne!(without, text, "the family states a defconfig");
    std::fs::write(&family, without).expect("write");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("BR2_LINUX_KERNEL_USE_CUSTOM_CONFIG=y"),
        "{text}"
    );
    assert!(
        text.contains("BR2_LINUX_KERNEL_CUSTOM_CONFIG_FILE=\"@files.")
            && text.contains("/saved.config\""),
        "{text}"
    );
    assert!(!text.contains("BR2_LINUX_KERNEL_USE_ARCH_DEFAULT_CONFIG=y"));

    // A file that is not there is an error at the board's key.
    std::fs::remove_file(board_dir.join("saved.config")).expect("remove");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("kernel.config"), "{err}");
}

/// A U-Boot defconfig sets a board's pins and voltages. A board that names
/// none is refused where the plan is made, and a family may not give one:
/// a board would otherwise be built with another board's, silently.
#[test]
fn a_board_names_its_own_u_boot_defconfig_and_a_family_gives_none() {
    let dir = project();
    let board = dir.path().join("examples/boards/zero-3e/board.toml");
    let text = std::fs::read_to_string(&board).expect("read");
    let without = text.replace("defconfig = \"radxa-zero-3-rk3566\"\n", "");
    assert_ne!(without, text);
    std::fs::write(&board, &without).expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("the board zero-3e names no U-Boot defconfig"),
        "{err}"
    );

    // The family naming one does not stand in for the board: it is refused.
    let family = dir.path().join("examples/boards/rk35xx/family.toml");
    let family_text = std::fs::read_to_string(&family).expect("read");
    let with = family_text.replace(
        "[bootloader]\nsource = \"u-boot\"\n",
        "[bootloader]\nsource = \"u-boot\"\ndefconfig = \"radxa-zero-3-rk3566\"\n",
    );
    assert_ne!(with, family_text);
    std::fs::write(&family, with).expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("family.toml: bootloader.defconfig"), "{err}");
    assert!(err.contains("a family states no U-Boot defconfig"), "{err}");
}

/// A kernel with nothing to start its configuration from is an error where
/// the plan is made: Buildroot would stop on it much later.
#[test]
fn a_kernel_with_no_starting_configuration_is_an_error_in_the_plan() {
    let dir = project();
    let family = dir.path().join("examples/boards/rk35xx/family.toml");
    let text = std::fs::read_to_string(&family).expect("read");
    let without: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("defconfig ="))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&family, without).expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("board.toml: kernel:"), "{err}");
    assert!(
        err.contains("the board zero-3e states no configuration for its kernel to start from"),
        "{err}"
    );
}

/// A product built from its own directory by a bare file name: the
/// directory of a fragment named with no directory is `.`, not an empty
/// path, which no step can read. And what a fragment names beside itself
/// is an input by itself: a file as that file alone, a directory as that
/// directory, and only a bare `@here@` as the fragment's whole directory.
#[test]
fn a_product_named_with_no_directory_has_its_fragments_directory() {
    let dir = project();
    let product = dir.path().join("examples/products/zero-3e-demo");
    let inputs_of = |nodes: &[serde_json::Value], id: &str| -> Vec<String> {
        nodes
            .iter()
            .filter(|n| n["id"] == id)
            .filter_map(|n| n["consts"]["path"]["value"].as_str())
            .map(str::to_string)
            .collect()
    };
    // As the example is: its fragment names one file beside itself, so the
    // product's directory (its README, its lock) is no input of a build.
    let out = plan(dir.path(), &["--json"]);
    assert!(out.status.success());
    let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let whole = inputs_of(nodes, "gaia.source.path");
    assert!(
        !whole
            .iter()
            .any(|path| path.ends_with("products/zero-3e-demo")),
        "the product's directory is an input: {whole:?}"
    );
    let single = inputs_of(nodes, "gaia.source.input");
    assert!(
        single
            .iter()
            .any(|path| path.ends_with("products/zero-3e-demo/busybox.fragment")),
        "the named file alone: {single:?}"
    );
    // A directory named beside the fragment, and the bare directory.
    std::fs::create_dir_all(product.join("patches/linux")).expect("mkdir");
    let fragment = product.join("os.fragment");
    let text = std::fs::read_to_string(&fragment).expect("read");
    std::fs::write(
        &fragment,
        format!("{text}BR2_GLOBAL_PATCH_DIR=\"@here@/patches\"\nBR2_ROOTFS_OVERLAY=\"@here@\"\n"),
    )
    .expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "plan",
            "product.toml",
            "--json",
            "--recipes",
            "../../../recipes",
            "--tool",
            "make=/usr/bin/make",
            "--tool",
            "mkfs_erofs=/usr/bin/mkfs.erofs",
            "--tool",
            "veritysetup=/usr/sbin/veritysetup",
            "--tool",
            "bwrap=/usr/bin/bwrap",
            "--tool",
            "mke2fs=/usr/sbin/mke2fs",
            "--tool",
            "debugfs=/usr/sbin/debugfs",
        ])
        .current_dir(&product)
        .env("GAIA_STORE", dir.path().join("store"))
        .env("GAIA_JOBS", "4")
        .env_remove("GAIA_CPUS")
        .env_remove("GAIA_BUILDROOT_DL")
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let paths = inputs_of(nodes, "gaia.source.path");
    println!("{paths:?}");
    assert!(
        paths.iter().any(|path| path == "."),
        "the product's own directory: {paths:?}"
    );
    assert!(
        !paths.iter().any(String::is_empty),
        "no empty path: {paths:?}"
    );
    assert!(
        paths.iter().any(|path| path == "patches"),
        "the named directory alone: {paths:?}"
    );
    let single = inputs_of(nodes, "gaia.source.input");
    assert!(
        single.iter().any(|path| path == "busybox.fragment"),
        "the named file alone: {single:?}"
    );
}

/// A component states a path that is a symbolic link, not a file.
#[test]
fn a_component_installs_a_symbolic_link() {
    let dir = project();
    let component = dir
        .path()
        .join("examples/components/usb-gadget-network/component.toml");
    let original = std::fs::read_to_string(&component).expect("read");
    let add =
        |entry: &str| std::fs::write(&component, format!("{original}\n{entry}")).expect("write");
    add("[[install]]\nfrom = { link = \"/run/board\" }\nto = \"/etc/board\"\n");
    let out = plan(dir.path(), &["--json"]);
    assert!(out.status.success());
    let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let links = nodes
        .iter()
        .find(|n| n["label"] == "zero-3e-demo.usb-gadget-network.links")
        .expect("the links step");
    assert_eq!(links["id"], "gaia.tree.links");
    assert_eq!(links["consts"]["owner"]["value"], "usb-gadget-network");
    assert_eq!(
        links["consts"]["links"]["value"],
        "[[\"/etc/board\",\"/run/board\"]]"
    );

    for (entry, key, message) in [
        (
            "[[install]]\nfrom = { link = \"/run/board\" }\nto = \"/etc/board\"\nmode = \"0755\"\n",
            ".mode",
            "a link has no mode of its own",
        ),
        (
            "[[install]]\nfrom = { link = \"\" }\nto = \"/etc/board\"\n",
            ".from.link",
            "a link needs a target",
        ),
        (
            "[[install]]\nfrom = { link = \"/run/board\", file = \"files/S41usb0\" }\nto = \"/etc/board\"\n",
            "install",
            "a link is not combined with another kind of source",
        ),
    ] {
        add(entry);
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2), "{entry}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(key) && err.contains(message), "{entry}: {err}");
    }
}

/// `slot-disk`: the slot installed on a data partition by the generator's
/// tool, and the board's partitions of those names filled with the boot
/// partition and that filesystem, as one first-flash file.
#[test]
fn a_first_flash_disk_fills_the_boards_partitions() {
    let dir = project();
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let component = dir
        .path()
        .join("examples/components/hello-rust/component.toml");
    let block = "[generate]\ntool = { source = \"src\", package = \"hello-rust\" }\ndescription = \"daemon\"\nargs = [\"tree\", \"@description@\", \"--slot\", \"@slot@\", \"@out@\"]\noutputs = [\"overlay.dts\", \"words\", \"manifest-boot.json\"]\n\n[generate.provides]\nboard-overlay = \"overlay.dts\"\nmanifest-boot = \"manifest-boot.json\"\ncmdline = \"words/cmdline.txt\"\ncmdline-slot = \"words/slot.txt\"\n\n[generate.image]\nargs = [\"part\", \"--payload\", \"@payload@\", \"--size\", \"@size@\", \"--out\", \"@out@\"]\n\n[generate.bundle]\nargs = [\"bundle\", \"--payload\", \"@payload@\", \"--rootfs\", \"@rootfs@\", \"--verity-table\", \"@verity-table@\", \"--product\", \"@product@\", \"--version\", \"@version@\", \"--payload-out\", \"@payload-out@\", \"--out\", \"@out@\"]\n\n[generate.data]\nargs = [\"data-partition\", \"--install\", \"@bundle@\", \"--boot-image\", \"@boot-image@\", \"--keys\", \"@keys@\", \"--time\", \"@time@\", \"--data-size\", \"@data-size@\", \"--out\", \"@out@\"]\nverify = [\"data-partition\", \"--verify\", \"@out@\", \"--boot-image\", \"@boot-image@\"]\nkeys = \"files/slot-keys\"\n";
    let original = std::fs::read_to_string(&component).expect("read");
    std::fs::write(&component, format!("{original}\n{block}")).expect("write");
    let files = component.parent().expect("dir").join("files");
    std::fs::create_dir_all(&files).expect("mkdir");
    std::fs::write(files.join("slot-keys"), "abcd bench\n").expect("write");
    let text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        format!(
            "{text}\n[descriptions]\ndaemon = \"daemon-board.toml\"\n\n[[partitions]]\nname = \"u-boot\"\nrole = \"bootloader\"\noffset = \"32K\"\nin_table = false\ncontent = \"u-boot-rockchip.bin\"\n\n[[partitions]]\nname = \"uboot-env\"\nrole = \"raw\"\ntype = \"3de21764-95bd-54bd-a5c3-4abe786f38a8\"\noffset = \"16M\"\nsize = \"128K\"\n\n[[partitions]]\nname = \"boot\"\nrole = \"boot\"\ntype = \"ebd0a0a2-b9e5-4433-87c0-68b6b72699c7\"\nsize = \"64M\"\n\n[[partitions]]\nname = \"data\"\nrole = \"data\"\ntype = \"0fc63daf-8483-4772-8e79-3d69d8477de4\"\nsize = \"256M\"\n"
        ),
    )
    .expect("write");
    std::fs::write(board_dir.join("daemon-board.toml"), "id = \"zero-3e\"\n").expect("write");
    edit(&product, "recipe = \"sd-image\"", "recipe = \"slot-disk\"");
    // slot-disk's images each go on into the next: none is a last image a
    // budget could hold.
    edit(&product, "budget = \"1G\"\n", "");
    edit(
        &product,
        "components = [\"usb-gadget-network\", \"extlinux\", \"hello-rust\"]",
        "components = [\"usb-gadget-network\", \"hello-rust\"]\ninitramfs = [\"extlinux\"]",
    );
    edit(
        &product,
        "id = \"zero-3e-demo\"",
        "id = \"zero-3e-demo\"\nboard_id = \"zero-3e\"\ndata_label = \"slots-data\"\nslot = \"base\"\ndevice = \"/dev/mmcblk0p3\"\nboot_size = 67108864\nproduct = \"demo\"\nversion = \"1.2.3\"\ndata_inode_ratio = 16384\ndata_inode_ratio_for = \"full-group\"",
    );

    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = String::from_utf8_lossy(&out.stdout)
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for line in [
        // The slot installed from its bundle, by the generator's tool.
        "zero-3e-demo::bundle.image -> zero-3e-demo::data.bundle",
        "hello-rust.tool.tree -> zero-3e-demo::data.tool",
        "zero-3e-demo::data.tree -> zero-3e-demo::datafs.tree",
        // The data run's boot image and the component's keys file.
        "zero-3e-demo::boot.image -> zero-3e-demo::data.boot_image",
        "zero-3e-demo.hello-rust.generate.data.keys.tree -> zero-3e-demo::data.keys",
        // The board's partitions, filled.
        "zero-3e-demo::boot.image -> zero-3e-demo::bootp.file",
        "zero-3e-demo::datafs.image -> zero-3e-demo::datap.content",
        "zero-3e-demo::bootp.partition -> zero-3e-demo::disk.partitions0",
        "zero-3e-demo::datap.partition -> zero-3e-demo::disk.partitions1",
        "zero-3e-demo.disk-layout -> zero-3e-demo::disk.layout",
        // The board's area outside the table, from the bootloader build,
        // and U-Boot's config the disk checks the environment against.
        "zero-3e-demo.bootloader.bootloader -> zero-3e-demo.blob.u-boot.from",
        "zero-3e-demo.blobs.list -> zero-3e-demo::disk.blobs",
        "zero-3e-demo.bootloader.bootloader -> zero-3e-demo::disk.bootloader",
        "zero-3e-demo::disk.image -> zero-3e-demo::flash.image",
        "zero-3e-demo::flash.file -> host.zero-3e-demo.flash",
        "zero-3e-demo::disk.image -> host.zero-3e-demo.disk",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let consts = |label: &str| {
        nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no stage {label}"))["consts"]
            .clone()
    };
    assert_eq!(
        consts("zero-3e-demo::datafs")["label"]["value"],
        "slots-data"
    );
    // Inodes for the filesystem grown on the device: a full group's.
    assert_eq!(
        consts("zero-3e-demo::datafs")["inode_ratio"]["value"],
        16384
    );
    assert_eq!(
        consts("zero-3e-demo::datafs")["inode_ratio_for"]["value"],
        "full-group"
    );
    assert_eq!(consts("zero-3e-demo::flash")["board"]["value"], "zero-3e");
    assert_eq!(consts("zero-3e-demo::flash")["format"]["value"], "disk");
    // Unsigned: the product names no key, so the first-flash file has none.
    let flash_key = consts("zero-3e-demo::flash")["key_env"]["value"].clone();
    assert!(
        flash_key.is_null() || flash_key == "",
        "an unsigned product's flash step is given no key: {flash_key}"
    );
    // A product that names a signing key: the first-flash file is signed
    // with the slot's key, the step given the variable's name and the key
    // id, never a key.
    let unsigned = std::fs::read_to_string(&product).expect("read");
    edit(
        &product,
        "board_id = \"zero-3e\"",
        "board_id = \"zero-3e\"\nsign_key_env = \"DEMO_SIGNING_KEY\"\nsign_key_id = \"9af003d92992f9c2211a1f5b8d33a08f610c5bae45c61f9f9f6c3a10442fdd64\"",
    );
    let json = plan(dir.path(), &["--json"]);
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let signed: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let stage = |label: &str| {
        signed["graph"]["graph"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no stage {label}"))["consts"]
            .clone()
    };
    for label in ["zero-3e-demo::flash", "zero-3e-demo::bundle"] {
        let consts = stage(label);
        assert_eq!(consts["key_env"]["value"], "DEMO_SIGNING_KEY", "{label}");
        assert_eq!(
            consts["key_id"]["value"],
            "9af003d92992f9c2211a1f5b8d33a08f610c5bae45c61f9f9f6c3a10442fdd64",
            "{label}"
        );
    }
    std::fs::write(&product, unsigned).expect("write");
    assert_eq!(consts("zero-3e-demo::bootp")["name"]["value"], "boot");
    assert_eq!(consts("zero-3e-demo::datap")["name"]["value"], "data");
    // The data partition's size in the board's layout: the run's
    // @data-size@ and the data filesystem's size, one number.
    assert_eq!(
        consts("zero-3e-demo::data")["data_size"]["value"],
        268_435_456
    );
    assert_eq!(consts("zero-3e-demo::datafs")["size"]["value"], 268_435_456);

    // A data partition with no size, while [generate.data] writes for it:
    // refused, naming the board.
    let text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        text.replace(
            "type = \"0fc63daf-8483-4772-8e79-3d69d8477de4\"\nsize = \"256M\"\n",
            "type = \"0fc63daf-8483-4772-8e79-3d69d8477de4\"\n",
        ),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("partition 'data' has no size, and"), "{err}");
    assert!(err.contains("board.toml"), "{err}");

    // `size = "fit"`: the data filesystem is the smallest that holds the
    // tree, plus the board's margin; the run's @data-size@ is the board's
    // max; the disk layout gives the partition no size, so it is its
    // content's.
    let sized = |size: &str| {
        let text = std::fs::read_to_string(&board).expect("read");
        let start = text.rfind("[[partitions]]\nname = \"data\"").expect("data");
        std::fs::write(
            &board,
            format!(
                "{}[[partitions]]\nname = \"data\"\nrole = \"data\"\ntype = \"0fc63daf-8483-4772-8e79-3d69d8477de4\"\n{size}",
                &text[..start]
            ),
        )
        .expect("write");
    };
    sized("size = \"fit\"\nmargin = \"8M\"\nmax = \"1G\"\n");
    let json = plan(dir.path(), &["--json"]);
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let consts = |label: &str| {
        nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no stage {label}"))["consts"]
            .clone()
    };
    let datafs = consts("zero-3e-demo::datafs");
    assert_eq!(datafs["fit"]["value"], true);
    assert_eq!(datafs["size"]["value"], 0);
    assert_eq!(datafs["margin"]["value"], 8_388_608);
    assert_eq!(datafs["max"]["value"], 1_073_741_824);
    assert_eq!(
        consts("zero-3e-demo::data")["data_size"]["value"],
        1_073_741_824
    );
    let layout = both["host_inputs"]
        .as_array()
        .expect("host inputs")
        .iter()
        .find(|i| i["port"] == "zero-3e-demo.disk-layout")
        .expect("the layout")["value"]["partitions"]
        .clone();
    let data = layout
        .as_array()
        .expect("partitions")
        .iter()
        .find(|p| p["name"] == "data")
        .expect("data");
    assert!(data["size"].is_null(), "{data}");

    // A run that names @data-size@, and no max: refused, naming the board.
    sized("size = \"fit\"\n");
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains("partition 'data' is sized from its contents")
            && err.contains("give the partition a `max`")
            && err.contains("board.toml"),
        "{err}"
    );
    // A margin is for a fitted partition only.
    sized("size = \"256M\"\nmargin = \"8M\"\n");
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains("partitions[3].margin") && err.contains("`size = \"fit\"`"),
        "{err}"
    );
}

/// A script an OS fragment names beside it (`@here@/post-build.sh`, for
/// Buildroot to run) is executable in the tree the build is given: the real
/// product path, from the fragment to the store, stopped before the OS
/// build. Stored 0644, Buildroot fails at `target-finalize` with
/// "Permission denied", after the whole root file system is built.
#[test]
fn a_script_a_fragment_names_is_executable_in_the_store() {
    use std::os::unix::fs::PermissionsExt;
    let dir = project();
    let product = dir.path().join("examples/products/zero-3e-demo");
    let script = product.join("post-build.sh");
    std::fs::write(&script, "#!/bin/sh\nexit 0\n").expect("write");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let fragment = product.join("os.fragment");
    let mut text = std::fs::read_to_string(&fragment).expect("read");
    text.push_str("BR2_ROOTFS_POST_BUILD_SCRIPT=\"@here@/post-build.sh\"\n");
    std::fs::write(&fragment, text).expect("write");

    // The plan names the step that stores it.
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = stdout
        .lines()
        .find(|l| l.contains("BR2_ROOTFS_POST_BUILD_SCRIPT=\"@files."))
        .expect("the script's line in the OS config");
    let index = line
        .split("@files.")
        .nth(1)
        .and_then(|rest| rest.split('@').next())
        .expect("the files index");
    let step = format!("zero-3e-demo.os.files.{index}");
    assert!(
        stdout
            .lines()
            .any(|l| l.contains(&step) && l.contains("gaia.source.input")),
        "{step} is a gaia.source.input step"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "build",
            "examples/products/zero-3e-demo/product.toml",
            "--recipes",
            "recipes",
            "--until",
            "gaia.source.input",
        ])
        .current_dir(dir.path())
        .env("GAIA_STORE", dir.path().join("store"))
        .env("GAIA_JOBS", "2")
        .env_remove("GAIA_EROFS_TOOL")
        .output()
        .expect("runs");
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "the build until the input steps");

    let mut found = Vec::new();
    let trees = dir.path().join("store/objects/tree");
    for shard in std::fs::read_dir(&trees).expect("trees") {
        for tree in std::fs::read_dir(shard.expect("shard").path()).expect("shard") {
            let stored = tree.expect("tree").path().join("post-build.sh");
            if stored.is_file() {
                found.push(
                    std::fs::metadata(&stored)
                        .expect("stat")
                        .permissions()
                        .mode()
                        & 0o777,
                );
            }
        }
    }
    assert_eq!(found, [0o755], "the stored script's mode");
}

/// The host plan is made from the Buildroot tree and the config, and from
/// the input trees the plan reads or needs, which the demo has none of. It
/// does not wait for the kernel's, U-Boot's, the blobs' or the files' trees,
/// and neither do the host tools, which are given the plan's trees only.
#[test]
fn the_host_plan_and_tools_do_not_wait_for_the_trees_they_do_not_read() {
    let dir = project();
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for edge in [
        "zero-3e-demo.buildroot.tree -> zero-3e-demo.host-plan.source",
        "zero-3e-demo.host-plan.plan -> zero-3e-demo.host-tools.plan",
        "zero-3e-demo.host-plan.os",
        "zero-3e-demo.host-plan.host",
        "zero-3e-demo.buildroot.tree -> zero-3e-demo.host-tools.source",
    ] {
        assert!(text.contains(edge), "no {edge:?} in the plan");
    }
    for edge in [
        "zero-3e.linux.tree -> zero-3e-demo.host-plan",
        "zero-3e.u-boot.tree -> zero-3e-demo.host-plan",
        "zero-3e.rkbin.tree -> zero-3e-demo.host-plan",
        "zero-3e.tf-a.tree -> zero-3e-demo.host-plan",
        "zero-3e-demo.os.files.0.tree -> zero-3e-demo.host-plan",
        "zero-3e-demo.os.files.4.tree -> zero-3e-demo.host-plan",
    ] {
        assert!(!text.contains(edge), "the plan waits for {edge:?}");
    }
    for from in [
        "zero-3e.linux.tree",
        "zero-3e.u-boot.tree",
        "zero-3e.rkbin.tree",
        "zero-3e.tf-a.tree",
        "zero-3e-demo.os.files.0.tree",
        "zero-3e-demo.os.files.4.tree",
    ] {
        let edge = format!("{from} -> zero-3e-demo.host-tools");
        assert!(!text.contains(&edge), "the host tools wait for {edge:?}");
    }
}

/// A kernel-module component is built against the image's kernel build,
/// with its toolchain, after the kernel's own modules, and its set is what
/// /lib/modules takes. It sets only `names`; anything the kernel build gives
/// is refused as a setting. It is not a root filesystem layer, a program, an
/// initramfs member or anything on a board with no kernel build.
#[test]
fn a_kernel_module_is_built_against_the_image_kernel() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let component = dir
        .path()
        .join("examples/components/hello-module/component.toml");
    edit(
        &product,
        "hello-rust = \"../../components/hello-rust/component.toml\"\n",
        "hello-rust = \"../../components/hello-rust/component.toml\"\nhello-module = \"../../components/hello-module/component.toml\"\n",
    );
    edit(
        &product,
        "\"hello-rust\"]",
        "\"hello-rust\", \"hello-module\"]",
    );
    let out = plan(dir.path(), &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in [
        "hello-module.build                      gaia.kernel-module",
        "hello-module.src.tree -> hello-module.build.source",
        "zero-3e-demo.kernel.kernel_build -> hello-module.build.kernel_build",
        "zero-3e-demo.kernel.toolchain -> hello-module.build.toolchain",
        "zero-3e-demo.kernel.modules -> hello-module.build.kernel_modules",
        "host.buildroot-host -> hello-module.build.host",
        "hello-module.build.modules -> zero-3e-demo.kernel.modules.from",
    ] {
        assert!(squeezed(&text).contains(&squeezed(line)), "{line}\n{text}");
    }
    // The kernel's own set no longer goes straight to /lib/modules, and the
    // module's build is no layer of its own.
    assert!(!text.contains("zero-3e-demo.kernel.modules -> zero-3e-demo.kernel.modules.from"));
    assert!(!text.contains("hello-module.layer"), "{text}");

    let refused = |want: &str| {
        let out = plan(dir.path(), &[]);
        assert_eq!(out.status.code(), Some(2));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(want), "{want}\n{err}");
    };
    // A setting the kernel build gives.
    edit(
        &component,
        "names = [\"hello\"]",
        "names = [\"hello\"]\nkernel_toolchain = \"gcc\"",
    );
    refused("build.settings.kernel_toolchain: a kernel-module build takes one setting, `names`");
    edit(&component, "\nkernel_toolchain = \"gcc\"", "");
    // No module named.
    edit(&component, "names = [\"hello\"]", "names = []");
    refused("build.settings.names: a kernel-module build names the modules it builds");
    edit(&component, "names = []", "names = [\"hello\"]");
    // A file taken from its build.
    let text = std::fs::read_to_string(&component).expect("read");
    std::fs::write(
        &component,
        format!("{text}\n[[install]]\nfrom = \"hello.ko\"\nto = \"/hello.ko\"\n"),
    )
    .expect("write");
    refused(
        "install[0].from: a kernel module's build is placed under /lib/modules/<release>/updates/",
    );
    std::fs::write(&component, text).expect("write");
    // In the initramfs.
    edit(
        &product,
        "\"hello-rust\", \"hello-module\"]",
        "\"hello-rust\"]\ninitramfs = [\"hello-module\"]",
    );
    refused(
        "hello-module is a kernel module, placed with the image's kernel: list it in the components of the image zero-3e-demo, not its initramfs",
    );
    edit(
        &product,
        "\"hello-rust\"]\ninitramfs = [\"hello-module\"]",
        "\"hello-rust\", \"hello-module\"]",
    );
    // On a board with no kernel build.
    // On a board with no kernel build (and no Rust component, whose
    // toolchain pins no std for that board).
    edit(
        &product,
        "\"hello-rust\", \"hello-module\"]",
        "\"hello-module\"]",
    );
    edit(
        &product,
        "boards/zero-3e/board.toml",
        "boards/generic-test/board.toml",
    );
    refused(
        "hello-module is a kernel module, and the board generic-test of the image zero-3e-demo has no kernel build of its own",
    );
}

/// The users, groups and units a component states reach what ships: the
/// accounts and services layers are in the slot's tree, the EROFS's input,
/// as in the root filesystem's; the services read the tree of the layers
/// before them, and the accounts the OS's.
#[test]
fn a_components_users_and_services_are_in_the_tree_that_ships() {
    let dir = project();
    let component = dir
        .path()
        .join("examples/components/usb-gadget-network/component.toml");
    let mut text = std::fs::read_to_string(&component).expect("read");
    text.push_str(
        "\n[[groups]]\nname = \"gadget\"\n\n[[users]]\nname = \"gadget\"\ngroup = \"gadget\"\ngroups = [\"dialout\"]\n\n[[services]]\nunit = \"usb-gadget.service\"\n\n[[services]]\nunit = \"left-off.service\"\nenable = false\n",
    );
    std::fs::write(&component, text).expect("write");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for line in [
        "zero-3e-demo.os.rootfs -> zero-3e-demo.accounts.base",
        "zero-3e-demo.os.layer.layer -> zero-3e-demo.services.layers0",
        "zero-3e-demo.usb-gadget-network.place0.layer -> zero-3e-demo.services.layers2",
        "zero-3e-demo.services.layer -> zero-3e-demo.rootfs.layers",
        "zero-3e-demo.accounts.layer -> zero-3e-demo.rootfs.layers",
        "zero-3e-demo.services.layer -> zero-3e-demo.system.layers",
        "zero-3e-demo.accounts.layer -> zero-3e-demo.system.layers",
        "zero-3e-demo.system.runtime-libs.tree -> zero-3e-demo::erofs.tree",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}"
        );
    }
    // What each node is given: the enabled units by component, and the
    // users and groups with the component that states them.
    let out = plan(dir.path(), &["--json"]);
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let consts = |label: &str| {
        json["graph"]["graph"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"))["consts"]
            .clone()
    };
    assert_eq!(
        consts("zero-3e-demo.services")["units"]["value"],
        r#"[["usb-gadget-network","usb-gadget.service"]]"#
    );
    let accounts = consts("zero-3e-demo.accounts");
    let users: serde_json::Value =
        serde_json::from_str(accounts["users"]["value"].as_str().expect("users")).expect("json");
    assert_eq!(users[0]["owner"], "usb-gadget-network");
    assert_eq!(users[0]["groups"][0], "dialout");
    assert_eq!(
        accounts["groups"]["value"],
        r#"[{"owner":"usb-gadget-network","name":"gadget","gid":null}]"#
    );
}

/// An image whose components state none has neither layer.
#[test]
fn without_users_or_services_there_is_no_accounts_or_services_layer() {
    let dir = project();
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.contains("zero-3e-demo.accounts"));
    assert!(!text.contains("zero-3e-demo.services"));
}

/// The K230D AI-CAM: its wrapped areas are gaia.firmware.k230 nodes between the
/// bootloader output and their blobs; an area without a wrap is planned as before.
#[test]
fn the_k230_wrapped_areas_go_through_firmware_k230() {
    let dir = project();
    let out = plan_product(
        dir.path(),
        "examples/products/k230d-ai-cam/product.toml",
        &[],
    );
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    for line in [
        "k230d-ai-cam.wrap.spl  ",
        "k230d-ai-cam.wrap.uboot-opensbi  ",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "missing node {line:?}\n{text}"
        );
    }
    for edge in [
        "k230d-ai-cam.bootloader.bootloader -> k230d-ai-cam.wrap.spl.from",
        "k230d-ai-cam.wrap.spl.wrapped -> k230d-ai-cam.blob.spl.from",
        "k230d-ai-cam.bootloader.bootloader -> k230d-ai-cam.wrap.uboot.from",
        "k230d-ai-cam.wrap.uboot.wrapped -> k230d-ai-cam.blob.uboot.from",
        "k230d-ai-cam.bootloader.bootloader -> k230d-ai-cam.wrap.uboot-opensbi.from",
        "k230d-ai-cam.wrap.uboot-opensbi.wrapped -> k230d-ai-cam.blob.uboot-opensbi.from",
    ] {
        assert!(text.contains(edge), "missing edge {edge:?}\n{text}");
    }
    // The environment areas are the board's own files: each a file input, as a
    // one-file tree and an artifact, into its blob; not fed from the bootloader.
    for edge in [
        "k230d-ai-cam.file.uboot-env.tree -> k230d-ai-cam.file-artifact.uboot-env.tree",
        "k230d-ai-cam.file-artifact.uboot-env.artifact -> k230d-ai-cam.blob.uboot-env.from",
        "k230d-ai-cam.file-artifact.uboot-env-redund.artifact -> k230d-ai-cam.blob.uboot-env-redund.from",
    ] {
        assert!(text.contains(edge), "missing edge {edge:?}\n{text}");
    }
    assert!(
        !text.contains("k230d-ai-cam.bootloader.bootloader -> k230d-ai-cam.blob.uboot-env"),
        "an environment area is fed from the bootloader:\n{text}"
    );
    assert!(!text.contains("k230d-ai-cam.wrap.uboot-env"), "{text}");
    assert!(
        text.contains("BR2_TARGET_UBOOT_BOARD_DEFCONFIG=\"k230d_canmv_junroc_ai_cam\""),
        "{text}"
    );
}

/// A file of the root filesystem made of the OS's and components' parts:
/// each fragment is placed alone and goes to the file's assembly, not to
/// the merge; the assembly reads the OS's tree and is merged as a layer.
#[test]
fn fragments_go_to_their_files_assembly_in_the_products_order() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let components = dir.path().join("examples/components");
    let gadget = components.join("usb-gadget-network/component.toml");
    let hello = components.join("hello-rust/component.toml");
    // The product calls it `extlinux`; its own name is extlinux-zero-3e.
    let extlinux = components.join("extlinux-zero-3e/component.toml");
    std::fs::write(
        components.join("extlinux-zero-3e/mdev.fragment"),
        "^mmcblk[0-9]+$ root:disk 0660\n",
    )
    .expect("write");
    std::fs::write(
        components.join("usb-gadget-network/files/mdev.fragment"),
        "^ttyGS[0-9]+$ root:root 0600\n",
    )
    .expect("write");
    let add = |path: &Path, text: &str| {
        let original = std::fs::read_to_string(path).expect("read");
        std::fs::write(path, format!("{original}\n{text}")).expect("write");
    };
    add(
        &gadget,
        "[[fragments]]\nfrom = { file = \"files/mdev.fragment\" }\nto = \"/etc/mdev.conf\"\n",
    );
    add(
        &extlinux,
        "[[fragments]]\nfrom = { file = \"mdev.fragment\" }\nto = \"/etc/mdev.conf\"\n",
    );
    add(
        &hello,
        "[[fragments]]\nfrom = \"share/mdev.conf\"\nto = \"/etc/mdev.conf\"\n",
    );
    edit(
        &product,
        "budget = \"1G\"\n",
        "budget = \"1G\"\n\n[[images.assembled]]\npath = \"/etc/mdev.conf\"\norder = [\"hello-rust\", \"os\", \"extlinux\", \"usb-gadget-network\"]\nrule_key = 0\n",
    );
    let out = plan(dir.path(), &["--json"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let graph = &both["graph"]["graph"];
    let nodes = graph["nodes"].as_array().expect("nodes");
    let label = |i: &serde_json::Value| {
        let n = &nodes[i.as_u64().expect("index") as usize];
        n["label"]
            .as_str()
            .or(n["id"].as_str())
            .unwrap_or("?")
            .to_string()
    };
    let edges: Vec<String> = graph["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .map(|e| {
            format!(
                "{}.{} -> {}.{}",
                label(&e["from"]["node"]),
                e["from"]["port"].as_str().unwrap_or_default(),
                label(&e["to"]["node"]),
                e["to"]["port"].as_str().unwrap_or_default()
            )
        })
        .collect();
    let node = |label: &str| {
        nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"))
    };
    let assembly = node("zero-3e-demo.assembled0");
    assert_eq!(assembly["id"], "gaia.tree.assemble");
    let value = |port: &str| assembly["consts"][port]["value"].clone();
    assert_eq!(value("path"), "/etc/mdev.conf");
    // The order by the components' own names.
    assert_eq!(
        value("order"),
        "[\"hello-rust\",\"os\",\"extlinux-zero-3e\",\"usb-gadget-network\"]"
    );
    assert_eq!(value("rule_key"), 0);
    let into = |to: &str| -> Vec<&String> { edges.iter().filter(|e| e.ends_with(to)).collect() };
    let parts: Vec<&String> = edges
        .iter()
        .filter(|e| e.contains("-> zero-3e-demo.assembled0.parts"))
        .collect();
    assert_eq!(parts.len(), 3, "{parts:?}");
    for owner in ["usb-gadget-network", "hello-rust", "extlinux-zero-3e"] {
        let place = format!("zero-3e-demo.{owner}.fragment0");
        assert_eq!(node(&place)["id"], "gaia.tree.place");
        assert!(
            parts
                .iter()
                .any(|e| e.starts_with(&format!("{place}.layer -> "))),
            "{owner}: {parts:?}"
        );
        // Not merged itself: the assembly's layer is.
        assert!(
            !edges
                .iter()
                .any(|e| e.starts_with(&format!("{place}.layer -> zero-3e-demo.rootfs."))),
            "{owner} is merged"
        );
    }
    // The gadget's fragment is beside it, hello-rust's in its build.
    assert!(
        into("zero-3e-demo.usb-gadget-network.fragment0.from")
            .iter()
            .any(|e| e.starts_with("zero-3e-demo.usb-gadget-network.fragment0.files.")),
        "{edges:?}"
    );
    assert_eq!(into("zero-3e-demo.hello-rust.fragment0.from").len(), 1);
    assert!(
        !into("zero-3e-demo.hello-rust.fragment0.from")[0].contains(".files."),
        "{edges:?}"
    );
    assert_eq!(into("zero-3e-demo.assembled0.base").len(), 1);
    assert!(
        into("zero-3e-demo.assembled0.base")[0].contains(".rootfs -> "),
        "the OS's tree: {edges:?}"
    );
    assert!(
        edges
            .iter()
            .any(|e| e.starts_with("zero-3e-demo.assembled0.layer -> zero-3e-demo.rootfs.layers")),
        "{edges:?}"
    );

    // A fragment the product does not order is refused when it is read.
    edit(
        &product,
        "order = [\"hello-rust\", \"os\", \"extlinux\", \"usb-gadget-network\"]",
        "order = [\"os\", \"extlinux\", \"usb-gadget-network\"]",
    );
    let out = plan(dir.path(), &[]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("hello-rust is not in the order of /etc/mdev.conf in the image zero-3e-demo"),
        "{err}"
    );
}

/// rpi-ramdisk-boot-generated: the generator's board overlay compiled and
/// proven on the board's device tree, then in boot.img at the path the
/// product names; the same generator's file is also a fragment of a
/// shared file, assembled into the built tree the initramfs is made of.
#[test]
fn a_generated_ramdisk_boot_takes_the_generators_overlay_and_fragment() {
    let dir = project();
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let component = dir
        .path()
        .join("examples/components/hello-rust/component.toml");
    let original = std::fs::read_to_string(&component).expect("read");
    std::fs::write(
        &component,
        format!(
            "{original}\n[generate]\ntool = {{ source = \"src\", package = \"hello-rust\" }}\ndescription = \"daemon\"\nargs = [\"tree\", \"@description@\", \"@out@\"]\noutputs = [\"overlay.dts\", \"mdev.conf\"]\n\n[generate.provides]\nboard-overlay = \"overlay.dts\"\n\n[[fragments]]\nfrom = {{ generated = \"mdev.conf\" }}\nto = \"/etc/mdev.conf\"\n"
        ),
    )
    .expect("write");
    let text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        format!("{text}\n[descriptions]\ndaemon = \"daemon-board.toml\"\n"),
    )
    .expect("write");
    std::fs::write(board_dir.join("daemon-board.toml"), "id = \"zero-3e\"\n").expect("write");
    edit(
        &product,
        "recipe = \"sd-image\"",
        "recipe = \"rpi-ramdisk-boot-generated\"",
    );
    edit(
        &product,
        "budget = \"1G\"\n",
        "budget = \"1G\"\n\n[[images.assembled]]\npath = \"/etc/mdev.conf\"\norder = [\"hello-rust\", \"os\"]\n",
    );
    edit(
        &product,
        "id = \"zero-3e-demo\"",
        "device_trees = \"rk3566-radxa-zero-3e.dtb\"\nboard_overlay = \"overlays/board.dtbo\"\ninitramfs_level = 9\ninitramfs_threads = 4\nconfig = \"kernel=kernel8.img\\ndtoverlay=board\\n\"\ncmdline = \"rdinit=/init\"",
    );
    let tools = [
        "--tool",
        "mformat=/opt/tools/mformat",
        "--tool",
        "mcopy=/opt/tools/mcopy",
    ];
    let out = plan(dir.path(), &tools);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = String::from_utf8_lossy(&out.stdout)
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    for line in [
        // The overlay: the generator's source, compiled by its contract
        // with the OS build's dtc, proven on the kernel build's trees.
        "zero-3e-demo.hello-rust.generate.tree -> zero-3e-demo::overlay.source",
        "hello-rust.src.tree -> zero-3e-demo::overlay.contract",
        "zero-3e-demo.host-tools.seed -> zero-3e-demo::overlay.tools",
        "zero-3e-demo.kernel.device_trees -> zero-3e-demo::overlay.base",
        "zero-3e-demo.kernel.device_trees -> zero-3e-demo::device_trees.from",
        // Into boot.img after the device trees, before config.txt.
        "zero-3e-demo::device_trees.tree -> zero-3e-demo::board_overlay.tree",
        "zero-3e-demo::overlay.overlay -> zero-3e-demo::board_overlay.from",
        "zero-3e-demo::board_overlay.tree -> zero-3e-demo::config.tree",
        "zero-3e-demo::cmdline.tree -> zero-3e-demo::fat.tree",
        "zero-3e-demo::overlay.overlay -> host.zero-3e-demo.overlay",
        "zero-3e-demo::serve.tree -> host.zero-3e-demo.boot",
        // The same generator's mdev.conf, a fragment of the built tree's.
        "zero-3e-demo.hello-rust.generate.tree -> zero-3e-demo.hello-rust.fragment0.from",
        "zero-3e-demo.hello-rust.fragment0.layer -> zero-3e-demo.assembled0.parts0",
        "zero-3e-demo.rootfs.runtime-libs.tree -> zero-3e-demo::initramfs.tree",
        "zero-3e-demo::initramfs.archive -> zero-3e-demo::compress.artifact",
        "zero-3e-demo::compress.compressed -> zero-3e-demo::cpio.from",
    ] {
        assert!(
            squeezed(&text).contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    assert!(
        !text.contains("zero-3e-demo::device_trees.tree -> zero-3e-demo::config.tree"),
        "the overlay is skipped\n{text}"
    );
    let mut args = tools.to_vec();
    args.push("--json");
    let json = plan(dir.path(), &args);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let consts = |label: &str| {
        &nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"))["consts"]
    };
    let overlay = consts("zero-3e-demo::overlay");
    assert_eq!(overlay["source_path"]["value"], "overlay.dts");
    assert_eq!(overlay["stated_path"]["value"], "");
    assert_eq!(
        overlay["contract_path"]["value"],
        "contracts/overlay-dtc.toml"
    );
    assert_eq!(overlay["base_name"]["value"], "rk3566-radxa-zero-3e.dtb");
    assert_eq!(
        consts("zero-3e-demo::board_overlay")["files"]["value"],
        "overlays/board.dtbo"
    );
    assert_eq!(consts("zero-3e-demo::compress")["level"]["value"], 9);
    assert_eq!(consts("zero-3e-demo::compress")["threads"]["value"], 4);

    // Without a generator that provides board-overlay, the plan says so.
    std::fs::write(
        &component,
        format!(
            "{original}\n[generate]\ntool = {{ source = \"src\", package = \"hello-rust\" }}\ndescription = \"daemon\"\nargs = [\"tree\", \"@description@\", \"@out@\"]\noutputs = [\"mdev.conf\"]\n\n[[fragments]]\nfrom = {{ generated = \"mdev.conf\" }}\nto = \"/etc/mdev.conf\"\n"
        ),
    )
    .expect("write");
    let out = plan(dir.path(), &tools);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(
            "takes the generated file of the role `board-overlay`; hello-rust provides none"
        ),
        "{err}"
    );
}

/// A host whose `/dev/shm` has quotas on and no `quota` program to read them
/// (a GitHub runner) builds: the automatic placement puts the work on the
/// disk and says so once, rather than stopping. The `quota` program is taken
/// out of the PATH the build sees; everything else on it stays.
#[test]
fn a_build_runs_where_the_shm_quota_cannot_be_read() {
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").expect("mountinfo");
    let quotas_on = mountinfo
        .lines()
        .any(|line| line.split_whitespace().nth(4) == Some("/dev/shm") && line.contains("quota"));
    let dir = project();
    // Every program on PATH but `quota`, as links in one directory.
    let bin = dir.path().join("path-without-quota");
    std::fs::create_dir_all(&bin).expect("mkdir");
    for part in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        for entry in std::fs::read_dir(&part).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let link = bin.join(&name);
            if name != "quota" && !link.exists() {
                let _ = std::os::unix::fs::symlink(entry.path(), link);
            }
        }
    }
    assert!(!bin.join("quota").exists());
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args([
            "build",
            "examples/products/zero-3e-demo/product.toml",
            "--recipes",
            "recipes",
            "--until",
            "gaia.source.input",
        ])
        .current_dir(dir.path())
        .env("PATH", &bin)
        .env("GAIA_STORE", dir.path().join("store"))
        .env("GAIA_JOBS", "2")
        .env_remove("GAIA_WORK_DIR")
        .env_remove("GAIA_EROFS_TOOL")
        .output()
        .expect("runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprint!("{stderr}");
    assert!(out.status.success(), "the build runs without `quota`");
    if quotas_on {
        assert_eq!(
            stderr
                .matches("gaia: work directories are on the disk:")
                .count(),
            1,
            "said once"
        );
        assert!(stderr.contains("`quota` could not be run"), "{stderr}");
    } else {
        println!("/dev/shm has no quota on here: the build is checked, the note is not");
    }
}

#[test]
fn the_lock_gives_the_buildroot_downloads_and_an_image_without_them_is_refused() {
    let dir = project();
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let text = squeezed(&String::from_utf8_lossy(&out.stdout));
    for line in [
        // The list Buildroot gives, checked against the lock's files, each
        // fetched by its digest from the places the lock names.
        "zero-3e-demo.os-sources gaia.os.buildroot.sources",
        "zero-3e-demo.os-downloads gaia.os.buildroot.locked-downloads",
        "buildroot-dl.busybox/busybox-1.37.0.tar.bz2 gaia.source.download",
        "zero-3e-demo.os-sources.sources -> zero-3e-demo.os-downloads.sources",
        "buildroot-dl.busybox/busybox-1.37.0.tar.bz2.file -> zero-3e-demo.os-downloads.fetched",
        // Every Buildroot build waits for them, and fetches nothing itself.
        "zero-3e-demo.os-downloads.downloads -> zero-3e-demo.host-tools.downloads",
        "zero-3e-demo.os-downloads.downloads -> zero-3e-demo.os.downloads",
        "zero-3e-demo.os-downloads.downloads -> zero-3e-demo.kernel.downloads",
        "zero-3e-demo.os-downloads.downloads -> zero-3e-demo.bootloader.downloads",
    ] {
        assert!(text.contains(line), "no {line:?} in the plan");
    }
    let lock = dir.path().join("examples/products/zero-3e-demo/gaia.lock");
    let locked = std::fs::read_to_string(&lock).expect("read");
    let start = locked
        .find("[source.\"zero-3e-demo.os.downloads\"]")
        .expect("the entry");
    let end = locked[start + 1..]
        .find("\n[")
        .map_or(locked.len(), |at| start + 1 + at + 1);
    std::fs::write(&lock, format!("{}{}", &locked[..start], &locked[end..])).expect("write");
    let out = plan(dir.path(), &[]);
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains(
            "zero-3e-demo.os.downloads is not in the lock; run `gaia lock examples/products/zero-3e-demo/product.toml`"
        ),
        "{error}"
    );
}

/// `gaia plan` notes an OS config with no way in, and is still a plan: the
/// demo has a console login, a network and dropbear, so no notice; without
/// the getty and dropbear it has none, and says which.
#[test]
fn the_plan_notes_an_os_with_no_way_in() {
    let dir = project();
    let out = plan(dir.path(), &[]);
    assert!(out.status.success());
    let all = |out: &Output| {
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    assert!(!all(&out).contains("way-in"), "{}", all(&out));
    let fragment = dir
        .path()
        .join("examples/products/zero-3e-demo/os.fragment");
    edit(&fragment, "BR2_TARGET_GENERIC_GETTY=y\n", "");
    edit(&fragment, "BR2_PACKAGE_DROPBEAR=y\n", "");
    let out = plan(dir.path(), &[]);
    assert!(out.status.success(), "a notice, not an error");
    let text = all(&out);
    assert!(
        text.contains("way-in  zero-3e-demo: the OS config has no console login"),
        "{text}"
    );
    assert!(text.contains("no way in"), "{text}");
    assert!(!text.contains("no network bring-up"), "{text}");
}

/// The ZERO 3E board's `[bootloader]` sets `usb_sign_of_life`: its line
/// `from`, replaced by `to`, or taken out.
fn sign_of_life(dir: &Path, from: &str, to: Option<&str>) {
    edit(
        &dir.join("examples/boards/zero-3e/board.toml"),
        &format!("usb_sign_of_life = {from}\n"),
        &to.map(|value| format!("usb_sign_of_life = {value}\n"))
            .unwrap_or_default(),
    );
}

/// The ZERO 3E example board has it on.
#[test]
fn a_usb_sign_of_life_patches_u_boot_and_adds_its_fragment_after_the_boards() {
    let dir = project();
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = squeezed(&String::from_utf8_lossy(&out.stdout));
    for line in [
        // U-Boot's source, with Gaia's three patches, is what the
        // bootloader build takes.
        "zero-3e-demo.os.zero-3e.u-boot.patched gaia.source.patch",
        "zero-3e-demo.os.zero-3e.u-boot.gaia-patch0 gaia.source.text",
        "zero-3e-demo.os.zero-3e.u-boot.gaia-patch0.tree -> zero-3e-demo.os.zero-3e.u-boot.patched.patches0",
        "zero-3e-demo.os.zero-3e.u-boot.gaia-patch1.tree -> zero-3e-demo.os.zero-3e.u-boot.patched.patches1",
        "zero-3e-demo.os.zero-3e.u-boot.gaia-patch2.tree -> zero-3e-demo.os.zero-3e.u-boot.patched.patches2",
        "zero-3e-demo.os.zero-3e.u-boot.patched.tree -> zero-3e-demo.bootloader.inputs",
        // The fragment, after the family's own.
        "zero-3e-demo.os.gaia.usb-sign-of-life gaia.source.text",
        "BR2_TARGET_UBOOT_CONFIG_FRAGMENT_FILES=\"@files.3@/u-boot.fragment @gaia.usb-sign-of-life@/usb-sign-of-life.fragment\"",
    ] {
        assert!(
            text.contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let consts = |label: &str| {
        &nodes
            .iter()
            .find(|n| n["label"] == label)
            .unwrap_or_else(|| panic!("no node {label}"))["consts"]
    };
    let fragment = consts("zero-3e-demo.os.gaia.usb-sign-of-life");
    assert_eq!(fragment["name"]["value"], "usb-sign-of-life.fragment");
    let fragment = fragment["text"]["value"].as_str().expect("text");
    assert!(fragment.contains("CONFIG_USB_FUNCTION_ACM=y"), "{fragment}");
    assert!(
        fragment.contains(
            "CONFIG_PREBOOT=\"setenv stdin serial,usbacm; setenv stdout serial,usbacm; setenv stderr serial,usbacm\""
        ),
        "{fragment}"
    );
    let patch = consts("zero-3e-demo.os.zero-3e.u-boot.gaia-patch0");
    assert!(
        patch["text"]["value"]
            .as_str()
            .expect("text")
            .contains("acm_stdio_start"),
        "{patch}"
    );
    assert_eq!(
        consts("zero-3e-demo.os.zero-3e.u-boot.patched")["paths"]["value"],
        "[\"0001-usb-gadget-f_acm-do-not-wait-for-a-host-in-acm_stdio.patch\",\"0002-usb-gadget-f_acm-bound-the-wait-for-the-host-to-take.patch\",\"0003-usb-dwc3-generic-stop-the-peripheral-before-the-OS-s.patch\"]"
    );
}

#[test]
fn without_a_usb_sign_of_life_u_boot_is_planned_as_before() {
    let dir = project();
    sign_of_life(dir.path(), "true", Some("false"));
    let off = plan(dir.path(), &["--json"]);
    assert!(off.status.success());
    sign_of_life(dir.path(), "false", None);
    let unset = plan(dir.path(), &["--json"]);
    assert!(unset.status.success());
    // `false` is the same plan as unset, node for node: the same keys,
    // so the same U-Boot.
    let graph = |out: &Output| -> serde_json::Value {
        let both: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        both["graph"].clone()
    };
    assert_eq!(graph(&unset), graph(&off));
    // And nothing of it is in the plan: U-Boot's source goes in as it is,
    // with the family's fragment alone.
    let text = String::from_utf8_lossy(&unset.stdout);
    for absent in [
        "usb-sign-of-life",
        "u-boot.patched",
        "gaia-patch",
        "gaia.source.text",
        "usbacm",
    ] {
        assert!(!text.contains(absent), "{absent:?} in the plan");
    }
}

#[test]
fn a_usb_sign_of_life_refuses_a_u_boot_the_patches_were_not_written_for() {
    let dir = project();
    edit(
        &dir.path().join("examples/products/zero-3e-demo/gaia.lock"),
        "commit = \"5508406582f6f7120dce0c4b3059819a41788db2\"",
        "commit = \"0000000000000000000000000000000000000001\"",
    );
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "planned");
    assert!(err.contains("bootloader.usb_sign_of_life"), "{err}");
    assert!(
        err.contains("written for U-Boot 5508406582f6f7120dce0c4b3059819a41788db2"),
        "{err}"
    );
    assert!(
        err.contains("0000000000000000000000000000000000000001"),
        "{err}"
    );
}

/// An image's `budget` is a step on its image output: the recipe's one
/// `gaia:image` output, or of several the one no stage takes (sd-image's
/// disk, not its slot), checked with the merged root's files by owner and
/// given on unchanged to the same output. An image with no root to count,
/// or a recipe with no image output, is refused by the key.
#[test]
fn an_images_budget_holds_its_image_output_to_it() {
    let dir = project();
    let out = plan(dir.path(), &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = squeezed(&String::from_utf8_lossy(&out.stdout));
    for edge in [
        "zero-3e-demo.rootfs.tree -> zero-3e-demo.budget.tree",
        "zero-3e-demo.rootfs.owners -> zero-3e-demo.budget.owners",
        "zero-3e-demo::disk.image -> zero-3e-demo.budget.image",
        "zero-3e-demo.budget.image -> host.zero-3e-demo.disk",
    ] {
        assert!(text.contains(edge), "no {edge:?} in\n{text}");
    }
    assert!(
        !text.contains("zero-3e-demo::disk.image -> host.zero-3e-demo.disk"),
        "{text}"
    );
    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let budget = both["graph"]["graph"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["label"] == "zero-3e-demo.budget")
        .expect("the budget step");
    assert_eq!(budget["id"], "gaia.size.budget");
    assert_eq!(
        budget["consts"]["budget"]["value"],
        "{\"total\":1073741824}"
    );

    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let text = std::fs::read_to_string(&product).expect("read");
    // No budget: the disk goes straight to the host, and no step checks it.
    std::fs::write(&product, text.replace("budget = \"1G\"\n", "")).expect("write");
    let out = plan(dir.path(), &[]);
    let plain = squeezed(&String::from_utf8_lossy(&out.stdout));
    assert!(
        plain.contains("zero-3e-demo::disk.image -> host.zero-3e-demo.disk"),
        "{plain}"
    );
    assert!(!plain.contains("gaia.size.budget"), "{plain}");

    // A recipe that gives no disk image has nothing to hold to a budget.
    std::fs::write(
        &product,
        text.replace("recipe = \"sd-image\"", "recipe = \"firmware\"")
            .replace("[images.settings]\nid = \"zero-3e-demo\"\n", ""),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("images[0].budget: recipe firmware gives no image")
            && err.contains("the image zero-3e-demo cannot be held to its budget"),
        "{err}"
    );

    // No `os`: no root whose files a budget counts.
    without_os(dir.path());
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("images[0].budget: the image zero-3e-demo has no `os`"),
        "{err}"
    );
}

/// The rk35xx family's `[bootloader]` with an overlay of rkbin's `tools`
/// directory, kept by `keep` (a file beside the family).
fn overlay(dir: &Path, keep: &str) {
    let family = dir.join("examples/boards/rk35xx");
    std::fs::write(family.join("assets/u-boot.keep"), keep).expect("keep");
    edit(
        &family.join("family.toml"),
        "fragments = [\"assets/u-boot.fragment\"]",
        "fragments = [\"assets/u-boot.fragment\"]\noverlay = { source = \"rkbin\", path = \"tools\", keep = \"assets/u-boot.keep\" }",
    );
}

#[test]
fn an_overlay_is_laid_on_u_boot_before_its_patches_and_the_plan_says_what_came_in() {
    let dir = project();
    // The example board has the USB sign of life on, which patches U-Boot:
    // off first, for the overlay alone.
    sign_of_life(dir.path(), "true", Some("false"));
    overlay(
        dir.path(),
        "# what the board takes\nboot_merger\n*.ini # loader configs\n",
    );
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = squeezed(&String::from_utf8_lossy(&out.stdout));
    for line in [
        "overlay zero-3e.u-boot: zero-3e.rkbin at f43a462e7a1429a9d407ae52b4745033034a6cf9 (tools), the 2 patterns of",
        "zero-3e-demo.os.zero-3e.u-boot.overlaid gaia.source.overlay",
        "zero-3e.u-boot.tree -> zero-3e-demo.os.zero-3e.u-boot.overlaid.source",
        "zero-3e.rkbin.tree -> zero-3e-demo.os.zero-3e.u-boot.overlaid.overlay",
        // No patches: the build takes the overlaid tree itself.
        "zero-3e-demo.os.zero-3e.u-boot.overlaid.tree -> zero-3e-demo.bootloader.inputs",
    ] {
        assert!(
            text.contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    // With patches (Gaia's own here), they apply to the overlaid tree.
    sign_of_life(dir.path(), "false", Some("true"));
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = squeezed(&String::from_utf8_lossy(&out.stdout));
    for line in [
        "zero-3e-demo.os.zero-3e.u-boot.overlaid.tree -> zero-3e-demo.os.zero-3e.u-boot.patched.source",
        "zero-3e-demo.os.zero-3e.u-boot.patched.tree -> zero-3e-demo.bootloader.inputs",
    ] {
        assert!(
            text.contains(&squeezed(line)),
            "the plan has no line {line:?}\n{text}"
        );
    }
    let json = plan(dir.path(), &["--json"]);
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let node = both["graph"]["graph"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["label"] == "zero-3e-demo.os.zero-3e.u-boot.overlaid")
        .expect("the overlay node");
    assert_eq!(node["consts"]["path"]["value"], "tools");
    assert_eq!(
        node["consts"]["keep"]["value"],
        "# what the board takes\nboot_merger\n*.ini # loader configs\n"
    );
}

#[test]
fn an_overlay_without_its_keep_list_or_with_an_empty_one_fails_by_key() {
    let dir = project();
    overlay(dir.path(), "# nothing kept\n");
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(err.contains("bootloader.overlay.keep"), "{err}");
    assert!(err.contains("u-boot.keep names no file"), "{err}");
    std::fs::remove_file(dir.path().join("examples/boards/rk35xx/assets/u-boot.keep")).expect("rm");
    let out = plan(dir.path(), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(err.contains("bootloader.overlay.keep"), "{err}");
}

/// Structured `[images.budget]` wires `total`, `partitions` and `components`
/// (mapping component keys to their owner names in `owners.json`, plus `os`)
/// straight into `gaia.size.budget`.
#[test]
fn an_images_budget_wires_partition_and_component_caps_into_size_budget() {
    let dir = project();
    let product = dir
        .path()
        .join("examples/products/zero-3e-demo/product.toml");
    let text = std::fs::read_to_string(&product).expect("read");
    std::fs::write(
        &product,
        text.replace(
            "budget = \"1G\"\n",
            "budget = { total = \"1G\", partitions = { boot = \"64M\", root = \"256M\" }, components = { os = \"128M\", usb-gadget-network = \"1M\" } }\n",
        ),
    )
    .expect("write");
    let json = plan(dir.path(), &["--json"]);
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let budget = both["graph"]["graph"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["label"] == "zero-3e-demo.budget")
        .expect("the budget step");
    assert_eq!(budget["id"], "gaia.size.budget");
    let parsed: serde_json::Value = serde_json::from_str(
        budget["consts"]["budget"]["value"]
            .as_str()
            .expect("budget json str"),
    )
    .expect("parse budget const");
    assert_eq!(parsed["total"], 1073741824);
    assert_eq!(parsed["partitions"]["boot"], 67108864);
    assert_eq!(parsed["partitions"]["root"], 268435456);
    assert_eq!(parsed["components"]["os"], 134217728);
    assert_eq!(parsed["components"]["usb-gadget-network"], 1048576);
}

/// Declarative extra boot files on `board.toml` (`[[boot.extra_files]]`) and
/// `product.toml` (`[[images.extra_boot_files]]`) merge by `to` (product wins)
/// and wire into `boot.extra_files` on recipes that declare `extra-boot-files`
/// (`slot-boot`, `slot-disk`); recipes without that input ignore board-level
/// entries cleanly and refuse explicit `images[].extra_boot_files`.
#[test]
fn extra_boot_files_wire_into_slot_boot_and_fail_closed_on_unsupported_recipes() {
    let dir = project();
    let board_dir = dir.path().join("examples/boards/zero-3e");
    let board = board_dir.join("board.toml");
    let product_dir = dir.path().join("examples/products/zero-3e-demo");
    let product = product_dir.join("product.toml");
    let component = dir
        .path()
        .join("examples/components/hello-rust/component.toml");

    std::fs::write(board_dir.join("board-extra.bin"), "board-bin").expect("write");
    std::fs::write(board_dir.join("shared.sig"), "board-sig").expect("write");
    std::fs::write(product_dir.join("shared.sig"), "product-sig").expect("write");
    std::fs::write(product_dir.join("product-extra.txt"), "prod-txt").expect("write");

    let board_text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        format!(
            "{board_text}\n[[boot.extra_files]]\nfrom = {{ file = \"board-extra.bin\" }}\nto = \"board-extra.bin\"\n\n[[boot.extra_files]]\nfrom = {{ file = \"shared.sig\" }}\nto = \"shared.sig\"\n"
        ),
    )
    .expect("write");

    // 1. On `sd-image` (no `extra-boot-files` recipe input), board-level
    //    `boot.extra_files` does not break planning.
    let out = plan(dir.path(), &[]);
    assert!(
        out.status.success(),
        "sd-image should ignore board boot.extra_files: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. Explicit `images[0].extra_boot_files` on `sd-image` fails closed.
    let orig_product = std::fs::read_to_string(&product).expect("read");
    std::fs::write(
        &product,
        format!(
            "{orig_product}\n[[images.extra_boot_files]]\nfrom = {{ file = \"product-extra.txt\" }}\nto = \"product-extra.txt\"\n"
        ),
    )
    .expect("write");
    let out = plan(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("images[0].extra_boot_files"), "{err}");
    assert!(err.contains("has no `extra-boot-files` input"), "{err}");

    // 3. On `slot-boot`, board + image extra boot files merge and wire into
    //    `boot.extra_files`, and `extra_file_args` reaches `boot`'s runs JSON.
    let block = "\n[generate]\ntool = { source = \"src\", package = \"hello-rust\" }\ndescription = \"daemon\"\nargs = [\"tree\", \"@description@\", \"--slot\", \"@slot@\", \"@out@\"]\noutputs = [\"overlay.dts\", \"words\", \"manifest-boot.json\"]\n\n[generate.provides]\nboard-overlay = \"overlay.dts\"\nmanifest-boot = \"manifest-boot.json\"\ncmdline = \"words/cmdline.txt\"\ncmdline-slot = \"words/slot.txt\"\n\n[generate.image]\nfit = [\"part\", \"--min-size\", \"--payload\", \"@payload@\", \"@extra-file-args@\"]\nargs = [\"part\", \"@description@\", \"--slot\", \"@slot@\", \"--payload\", \"@payload@\", \"@extra-file-args@\", \"--size\", \"@size@\", \"--out\", \"@out@\"]\nverify = [\"part\", \"--verify\", \"@out@\", \"@extra-file-args@\"]\nextra_file_args = [\"--extra-file\", \"@extra-src@:@extra-dest@\"]\n\n[generate.bundle]\nargs = [\"bundle\", \"--payload\", \"@payload@\", \"--rootfs\", \"@rootfs@\", \"--verity-table\", \"@verity-table@\", \"--product\", \"@product@\", \"--version\", \"@version@\", \"--payload-out\", \"@payload-out@\", \"--out\", \"@out@\"]\nsignature = \"lemnos-slot-bundle\"\n";
    let comp_text = std::fs::read_to_string(&component).expect("read");
    std::fs::write(&component, format!("{comp_text}{block}")).expect("write");
    let board_text = std::fs::read_to_string(&board).expect("read");
    std::fs::write(
        &board,
        format!("{board_text}\n[descriptions]\ndaemon = \"daemon-board.toml\"\n"),
    )
    .expect("write");
    std::fs::write(board_dir.join("daemon-board.toml"), "id = \"zero-3e\"\n").expect("write");
    edit(
        &board,
        "[kernel]\n",
        "[kernel]\ncmdline = \"console=ttyS2,1500000 rootwait\"\n",
    );

    let slot_product = orig_product
        .replace("recipe = \"sd-image\"", "recipe = \"slot-boot\"")
        .replace(
            "components = [\"usb-gadget-network\", \"extlinux\", \"hello-rust\"]",
            "components = [\"usb-gadget-network\", \"hello-rust\"]\ninitramfs = [\"extlinux\"]",
        )
        .replace(
            "id = \"zero-3e-demo\"",
            "slot = \"base\"\ndevice = \"/dev/mmcblk0p3\"\nboot_size = 67108864\nproduct = \"demo\"\nversion = \"1.2.3\"",
        );
    std::fs::write(
        &product,
        format!(
            "{slot_product}\n[[images.extra_boot_files]]\nfrom = {{ file = \"shared.sig\" }}\nto = \"shared.sig\"\n\n[[images.extra_boot_files]]\nfrom = {{ file = \"product-extra.txt\" }}\nto = \"sub/product-extra.txt\"\n"
        ),
    )
    .expect("write");

    let out = plan(dir.path(), &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        squeezed(&text)
            .contains("zero-3e-demo.extra-boot-files.tree -> zero-3e-demo::boot.extra_files"),
        "expected extra-boot-files edge in plan:\n{text}"
    );

    let json = plan(dir.path(), &["--json"]);
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let both: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let nodes = both["graph"]["graph"]["nodes"].as_array().expect("nodes");
    let boot = nodes
        .iter()
        .find(|n| n["label"] == "zero-3e-demo::boot")
        .expect("boot node");
    let runs: serde_json::Value =
        serde_json::from_str(boot["consts"]["runs"]["value"].as_str().expect("runs"))
            .expect("runs json");
    assert_eq!(
        runs["extra_file_args"],
        serde_json::json!(["--extra-file", "@extra-src@:@extra-dest@"])
    );
    // Exactly 3 merged extra boot files: board-extra.bin, shared.sig (product wins), sub/product-extra.txt.
    let places: Vec<&serde_json::Value> = nodes
        .iter()
        .filter(|n| {
            n["id"] == "gaia.tree.place"
                && n["label"]
                    .as_str()
                    .is_some_and(|l| l.starts_with("zero-3e-demo.extra-boot-file."))
        })
        .collect();
    assert_eq!(places.len(), 3, "expected 3 merged extra boot files");
    let squeezed_plan = squeezed(&text);
    for expected in [
        "zero-3e-demo.extra-boot-file.0.placements gaia:placements /board-extra.bin",
        "zero-3e-demo.extra-boot-file.1.placements gaia:placements /shared.sig",
        "zero-3e-demo.extra-boot-file.2.placements gaia:placements /sub/product-extra.txt",
    ] {
        assert!(
            squeezed_plan.contains(expected),
            "expected {expected:?} in plan:\n{text}"
        );
    }
    // Verify `shared.sig` came from product_dir (overriding board_dir).
    let shared_src = nodes
        .iter()
        .find(|n| n["label"] == "zero-3e-demo.extra-boot-file.1.input")
        .expect("shared.sig input node");
    assert!(
        shared_src["consts"]["path"]["value"]
            .as_str()
            .expect("path")
            .contains("examples/products/zero-3e-demo/shared.sig"),
        "expected product shared.sig to override board: {shared_src}"
    );
}

/// The lock's digest over the OS's files holds their paths relative to the
/// product, so it is the same however the product is named: by a path from
/// the checkout, by `./product.toml`, or by `product.toml` alone, whose
/// parent directory is the empty path.
#[test]
fn a_committed_lock_matches_however_the_product_is_named() {
    let dir = project();
    let product = dir.path().join("examples/products/zero-3e-demo");
    for (cwd, name) in [
        (dir.path(), "examples/products/zero-3e-demo/product.toml"),
        (product.as_path(), "./product.toml"),
        (product.as_path(), "product.toml"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
            .args(["lock", name, "--check"])
            .current_dir(cwd)
            .env("GAIA_STORE", dir.path().join("store"))
            .output()
            .expect("runs");
        assert!(
            out.status.success(),
            "gaia lock {name} --check in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
