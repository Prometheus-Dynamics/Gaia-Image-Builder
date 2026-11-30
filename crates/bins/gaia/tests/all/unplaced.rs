//! What a component or an image states that its place in the image would
//! drop without a word is refused by `gaia plan`, by its key. With no `os`,
//! an image takes its components' build output alone: their installs,
//! fragments, accounts, services, kernel contract, generator and kernel
//! module would be dropped. A data component gives its build output
//! alone, OS or not. An initramfs component's kernel contract is checked
//! nowhere. Nothing real runs: the projects are planned only.

use std::path::Path;
use std::process::{Command, Output};

const PYTHON: &str = "version = 1\nname = \"motd\"\n\n[sources.src]\npath = \"src\"\n\n[sources.wheels]\npath = \"wheels\"\n\n[build]\nbuilder = \"python\"\nsource = \"src\"\n\n[build.settings]\nplatform = \"\"\ninterpreter = \"/usr/bin/python3\"\n";

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// A project of one image on an x86_64 board, with the recipes, and the
/// component `motd` (a python build, plus `extra`) under `list`. `image`
/// is added to the image's table.
fn project(list: &str, extra: &str, image: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    super::os::copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../recipes"),
        &root.join("recipes"),
    );
    write(
        &root.join("boards/pc/board.toml"),
        "version = 1\nname = \"pc\"\n\n[target]\narch = \"x86_64\"\nos = \"linux\"\n",
    );
    let c = root.join("components/motd");
    write(&c.join("component.toml"), &format!("{PYTHON}{extra}"));
    write(
        &c.join("src/pyproject.toml"),
        "[project]\nname = \"hello\"\n",
    );
    write(&c.join("wheels/.keep"), "");
    write(&c.join("motd"), "Hello.\n");
    write(&c.join("x.fragment"), "x\n");
    write(&c.join("slot-kernel.toml"), "");
    let recipe = if list == "data" {
        "data-ext4"
    } else {
        "firmware"
    };
    write(
        &root.join("product.toml"),
        &format!(
            "version = 1\nname = \"hello\"\n\n[components]\nmotd = \"components/motd/component.toml\"\n\n[[images]]\nname = \"files\"\nboard = \"boards/pc/board.toml\"\n{list} = [\"motd\"]\nrecipe = \"{recipe}\"\n{image}"
        ),
    );
    dir
}

fn gaia(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
        .args(args)
        .current_dir(dir)
        .env("GAIA_STORE", dir.join("store"))
        .env_remove("XDG_CACHE_HOME")
        .output()
        .expect("runs");
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    out
}

/// Locks and plans the project: the plan's stderr, and whether it passed.
fn plan(dir: &Path) -> (bool, String) {
    assert!(gaia(dir, &["lock", "product.toml"]).status.success());
    let out = gaia(
        dir,
        &[
            "plan",
            "product.toml",
            "--tool",
            "python=/usr/bin/python3",
            "--tool",
            "mke2fs=/usr/sbin/mke2fs",
            "--tool",
            "debugfs=/usr/sbin/debugfs",
        ],
    );
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn refused(dir: &Path, key: &str, wants: &[&str]) {
    let (passed, err) = plan(dir);
    assert!(!passed, "planned");
    assert!(err.contains(key), "no {key:?} in {err}");
    for want in wants {
        assert!(err.contains(want), "no {want:?} in {err}");
    }
}

#[test]
fn an_image_with_no_os_takes_a_components_build_alone() {
    let dir = project("components", "", "");
    let (passed, err) = plan(dir.path());
    assert!(passed, "{err}");
}

#[test]
fn an_image_with_no_os_refuses_a_components_install_entries() {
    let dir = project(
        "components",
        "\n[[install]]\nfrom = { file = \"motd\" }\nto = \"/etc/motd\"\nmode = \"0644\"\n",
        "",
    );
    refused(
        dir.path(),
        "images[0].components",
        &[
            "the image files has no `os`, so motd's install[0] would be dropped",
            "install entries are placed into an OS's root filesystem or an initramfs",
        ],
    );
}

#[test]
fn an_image_with_no_os_refuses_what_only_an_os_takes() {
    for (extra, key) in [
        ("\n[[groups]]\nname = \"gadget\"\n", "groups[0]"),
        (
            "\n[[users]]\nname = \"gadget\"\ngroup = \"gadget\"\n\n[[groups]]\nname = \"gadget\"\n",
            "users[0]",
        ),
        ("\n[[services]]\nunit = \"motd.service\"\n", "services[0]"),
        (
            "\n[requires]\nkernel_contract = { source = \"src\", path = \"slot-kernel.toml\" }\n",
            "requires.kernel_contract",
        ),
        (
            "\n[generate]\ntool = { source = \"src\", package = \"hello\" }\ndescription = \"motd\"\nargs = [\"@out@\"]\noutputs = [\"motd\"]\n",
            "generate",
        ),
    ] {
        let dir = project("components", extra, "");
        refused(
            dir.path(),
            "images[0].components",
            &[&format!("so motd's {key} would be dropped")],
        );
    }
}

#[test]
fn an_image_with_no_os_refuses_a_kernel_module() {
    let dir = project("components", "", "");
    let module = dir.path().join("components/module");
    write(
        &module.join("component.toml"),
        "version = 1\nname = \"module\"\n\n[sources.src]\npath = \"src\"\n\n[build]\nbuilder = \"kernel-module\"\nsource = \"src\"\n\n[build.settings]\nnames = [\"hello\"]\n",
    );
    write(&module.join("src/Kbuild"), "obj-m += hello.o\n");
    let product = dir.path().join("product.toml");
    let text = std::fs::read_to_string(&product).expect("read");
    write(
        &product,
        &text
            .replace(
                "motd = \"components/motd/component.toml\"",
                "motd = \"components/motd/component.toml\"\nmodule = \"components/module/component.toml\"",
            )
            .replace("components = [\"motd\"]", "components = [\"motd\", \"module\"]"),
    );
    refused(
        dir.path(),
        "images[0].components",
        &[
            "so module's build would be dropped",
            "a kernel module is built with an OS's kernel",
        ],
    );
}

#[test]
fn a_data_component_gives_its_build_alone() {
    let dir = project(
        "data",
        "\n[[install]]\nfrom = { file = \"motd\" }\nto = \"/etc/motd\"\n",
        "",
    );
    refused(
        dir.path(),
        "images[0].data",
        &[
            "the image files takes its data components' build output alone, so motd's install[0] would be dropped",
        ],
    );
}

#[test]
fn an_initramfs_components_kernel_contract_is_refused() {
    let dir = project(
        "initramfs",
        "\n[requires]\nkernel_contract = { source = \"src\", path = \"slot-kernel.toml\" }\n",
        "",
    );
    refused(
        dir.path(),
        "images[0].initramfs",
        &["so motd's requires.kernel_contract would be dropped"],
    );
}
