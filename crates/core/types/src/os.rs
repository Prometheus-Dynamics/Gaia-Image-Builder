//! An OS build's configuration, as the graph gives it to `gaia.os.buildroot`:
//! config fragments, the trees they name, and the packages whose source is
//! one of those trees.

use daedalus::prelude::Type;
use serde::{Deserialize, Serialize};

/// A block of Buildroot config: `BR2_...=value` and `# BR2_... is not set`
/// lines. A value may name one of the build's input trees as `@name@`; the
/// step replaces it with the tree's path, so the text, and the key, do not
/// change with where the store is.
#[derive(Clone, Debug, PartialEq, Eq, Type, Serialize, Deserialize)]
#[type_key("gaia:buildroot-fragment")]
pub struct ConfigFragment {
    /// Names the fragment in errors and in the key. Unique in one build.
    pub name: String,
    pub text: String,
}

/// The file each of Buildroot's own U-Boot output formats installs, by its
/// option. A U-Boot file under another name is a custom format
/// (`BR2_TARGET_UBOOT_FORMAT_CUSTOM_NAME`); the SPL's is
/// `BR2_TARGET_UBOOT_SPL_NAME`.
pub const UBOOT_FORMATS: [(&str, &str); 6] = [
    ("BR2_TARGET_UBOOT_FORMAT_BIN", "u-boot.bin"),
    ("BR2_TARGET_UBOOT_FORMAT_DTB", "u-boot.dtb"),
    ("BR2_TARGET_UBOOT_FORMAT_DTB_BIN", "u-boot-dtb.bin"),
    ("BR2_TARGET_UBOOT_FORMAT_DTB_IMG", "u-boot-dtb.img"),
    ("BR2_TARGET_UBOOT_FORMAT_IMG", "u-boot.img"),
    ("BR2_TARGET_UBOOT_FORMAT_ITB", "u-boot.itb"),
];

/// The host side of a Buildroot run: make, an optional CPU pin, the job
/// count, the download cache, the compiler cache's directory and a mirror.
#[derive(Clone, Debug, PartialEq, Eq, Type, Serialize, Deserialize)]
#[type_key("gaia:buildroot-host")]
pub struct BuildrootHost {
    /// Absolute path of the make program.
    pub make: String,
    /// Absolute path of `taskset`, used when `cpus` is set.
    pub taskset: String,
    /// A CPU list such as `6-31`; empty for no pinning.
    pub cpus: String,
    /// Make jobs, at least 1.
    pub jobs: u32,
    /// Absolute path of the download cache (`BR2_DL_DIR`).
    pub download_dir: String,
    /// Absolute path of the download pool: Buildroot's downloads by their
    /// sha256, shared by every store on the machine (see `dlpool` in
    /// `gaia-os-buildroot`). Empty: none. In no key, as the download
    /// directory is not.
    #[serde(default)]
    pub download_pool: String,
    /// Absolute path of the compiler cache's directory (`BR2_CCACHE_DIR`),
    /// shared by every build of one store. Empty: none given, and a build
    /// keeps its cache in its own directory.
    #[serde(default)]
    pub ccache_dir: String,
    /// A primary download site (`BR2_PRIMARY_SITE`), tried before each
    /// package's own site. Empty: none. The package's own site and the
    /// backup site stay as the fallback.
    #[serde(default)]
    pub mirror: String,
    /// Stop when the configuration is resolved and every line of it held:
    /// make no host tools. For a check of a product that compiles nothing.
    #[serde(default)]
    pub config_only: bool,
    /// Dev reuse (`gaia build --dev-reuse`): the directory the warm Buildroot
    /// output directories are kept in, one for each identity. Empty: off,
    /// every build is clean. Never on for a release.
    #[serde(default)]
    pub dev_reuse: String,
    /// Absolute path of `bwrap` (bubblewrap): each make runs under it with
    /// its output directory at one fixed path, so two builds of the same
    /// inputs write the same paths into their files. Empty: none, and the
    /// build runs at its own path.
    #[serde(default)]
    pub bwrap: String,
    /// Every download is in the download directory already, put there from
    /// the lock (`gaia.os.buildroot.locked-downloads`): Buildroot is given
    /// no site to fetch from, so a file the lock lacks fails the make
    /// instead of being fetched. Set by the step, from its `downloads`
    /// input; in no key, as the files are the config's.
    #[serde(default)]
    pub locked: bool,
    /// What `GAIA_BUILDROOT_PATCHES` says of Gaia's own Buildroot patches:
    /// empty or `on` applies the ones made for the source's version, `off`
    /// builds the source unpatched, and only a stand-in Buildroot in a test
    /// (one with no `BR2_VERSION`: a real one fails the step); anything else
    /// fails the step. Not in a key
    /// itself: the patches' key entry says which.
    #[serde(default)]
    pub patches: String,
    /// What `GAIA_BUILDROOT_ROOT` says: `machine` runs every make on this
    /// machine's own root, with its compilers in the key; empty, in the
    /// pinned one (`gaia.os.buildroot.root`). In no key itself.
    #[serde(default)]
    pub machine: bool,
    /// Absolute path of the stored root filesystem the makes run in. Set by
    /// the step, from its `root` input. Empty: this machine's own.
    #[serde(default)]
    pub root: String,
}

/// A package Buildroot builds from one of the input trees instead of
/// downloading it (`<PACKAGE>_OVERRIDE_SRCDIR`).
#[derive(Clone, Debug, PartialEq, Eq, Type, Serialize, Deserialize)]
#[type_key("gaia:source-override")]
pub struct SourceOverride {
    /// Buildroot's package name, in make's form (`LINUX`, `UBOOT`).
    pub package: String,
    /// The input tree, by name.
    pub input: String,
}

/// A contract the kernel's final configuration must meet: a file in one of
/// the input trees that lists the options a boot path needs built in, read
/// for one kind of image, with the board's own storage drivers beside it.
/// The step checks it once the kernel is configured, before it compiles.
#[derive(Clone, Debug, PartialEq, Eq, Type, Serialize, Deserialize)]
#[type_key("gaia:kernel-contract")]
pub struct KernelContract {
    /// The input tree that holds the file, by name.
    pub input: String,
    /// The file in that tree.
    pub path: String,
    /// Who asks, for the failure: the component that states the contract.
    pub asked_by: String,
    /// The board the kernel is for, for the failure.
    pub board: String,
    /// The image kind the contract is read for (`disk` or `mtd`).
    pub kind: String,
    /// The board's boot firmware, by the contract's name for it; empty for
    /// a board with none of its own.
    pub firmware: String,
    /// The board's storage drivers, as `.config` writes them
    /// (`CONFIG_...`): each must be built in.
    pub storage_drivers: Vec<String>,
}

/// What an OS build is made from besides its provider's source: fragments,
/// the names of its input trees in port order, source overrides and
/// external trees.
#[derive(Clone, Debug, Default, PartialEq, Eq, Type, Serialize, Deserialize)]
#[type_key("gaia:os-config")]
pub struct OsConfig {
    /// Applied in order; a later line for a symbol replaces an earlier one.
    pub fragments: Vec<ConfigFragment>,
    /// The input trees' names: the first port's tree is `inputs[0]`.
    pub inputs: Vec<String>,
    pub overrides: Vec<SourceOverride>,
    /// Input trees given to Buildroot as `BR2_EXTERNAL`, by name.
    pub externals: Vec<String>,
    /// Contracts the kernel's final configuration must meet.
    #[serde(default)]
    pub kernel_contracts: Vec<KernelContract>,
    /// Users and groups of Buildroot's users table that the image removes
    /// from the root afterwards, by name: the root is not held to have
    /// them, and must not. Left out when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_accounts: Vec<String>,
    /// The output the build makes, by its name in the plan
    /// (`<image>.os`, `<image>.os.kernel`, ...): the build a later one of
    /// the same output is compared with, to say why it starts from nothing.
    /// In no key. Left out when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
}

/// The prefixes of the config symbols that belong to a package, the kernel,
/// a bootloader or a file system image (`BR2_TARGET_`), or the root
/// filesystem's files: none of them is read by the values the host tools
/// share (see [`OsConfig::host_inputs`]).
pub const TARGET_SYMBOLS: [&str; 4] = [
    "BR2_PACKAGE_",
    "BR2_LINUX_KERNEL_",
    "BR2_TARGET_",
    "BR2_ROOTFS_",
];

impl OsConfig {
    /// The input trees the host plan reads or needs, in the inputs' order:
    /// the externals (Buildroot reads their descriptions and packages), and
    /// the tree a `BR2_GLOBAL_PATCH_DIR` names (Buildroot stops when that
    /// directory does not exist). Every other input is not read by the plan,
    /// so the plan does not wait for it.
    pub fn plan_inputs(&self) -> Vec<String> {
        let patch_dirs: Vec<&str> = self
            .fragments
            .iter()
            .flat_map(|fragment| fragment.text.lines())
            .filter(|line| line.trim_start().starts_with("BR2_GLOBAL_PATCH_DIR="))
            .flat_map(|line| line.split('@').skip(1).step_by(2))
            .collect();
        self.inputs
            .iter()
            .filter(|name| self.externals.contains(name) || patch_dirs.contains(&name.as_str()))
            .cloned()
            .collect()
    }

    /// The input trees the host tools are built from or may be, in the
    /// inputs' order: the plan's (`plan_inputs`), and every tree a config
    /// line names whose symbol is not a target's or a package's own. The
    /// host tools' shared values read only global symbols (`BR2_HOST_DIR`,
    /// the compiler cache's); a host package whose own values name a tree
    /// is built by each build, not with the host tools. So a tree named by
    /// a package's, the kernel's, a bootloader's or the root filesystem's
    /// symbol ([`TARGET_SYMBOLS`]) is not waited for, and a tree named by
    /// any other symbol is. An override's tree is not either: an overridden
    /// host package is built by each build.
    pub fn host_inputs(&self) -> Vec<String> {
        let plan = self.plan_inputs();
        let global: Vec<&str> = self
            .fragments
            .iter()
            .flat_map(|fragment| fragment.text.lines())
            .map(str::trim_start)
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split_once('='))
            .filter(|(symbol, _)| {
                !TARGET_SYMBOLS
                    .iter()
                    .any(|prefix| symbol.trim().starts_with(prefix))
            })
            .flat_map(|(_, value)| value.split('@').skip(1).step_by(2))
            .collect();
        self.inputs
            .iter()
            .filter(|name| plan.contains(name) || global.contains(&name.as_str()))
            .cloned()
            .collect()
    }

    /// An error for an input named twice, or an override, an external or a
    /// kernel contract that names no input.
    pub fn check(&self) -> Result<(), String> {
        for (i, name) in self.inputs.iter().enumerate() {
            if self.inputs[..i].contains(name) {
                return Err(format!("the input {name:?} is named twice"));
            }
            if name.is_empty() || name.contains('@') {
                return Err(format!(
                    "the input name {name:?} is empty or has an @ in it"
                ));
            }
        }
        let named = |name: &str, what: &str| {
            if self.inputs.iter().any(|input| input == name) {
                Ok(())
            } else {
                Err(format!("{what} names no input {name:?}"))
            }
        };
        for o in &self.overrides {
            named(&o.input, &format!("the override of {}", o.package))?;
            let valid = !o.package.is_empty()
                && o.package
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if !valid {
                return Err(format!(
                    "{:?} is not a package in make's form (LINUX, UBOOT)",
                    o.package
                ));
            }
        }
        for e in &self.externals {
            named(e, "an external tree")?;
        }
        for contract in &self.kernel_contracts {
            named(
                &contract.input,
                &format!("the kernel contract of {}", contract.asked_by),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plan needs the externals and the global patch directory's tree,
    /// in the inputs' order, and no other input.
    #[test]
    fn the_plan_needs_the_externals_and_the_patch_directory_only() {
        let config = OsConfig {
            output: String::new(),
            fragments: vec![ConfigFragment {
                name: "f".into(),
                text:
                    "BR2_GLOBAL_PATCH_DIR=\"@patches@/gaia\"\n# BR2_GLOBAL_PATCH_DIR is not set\n"
                        .into(),
            }],
            inputs: ["kernel", "patches", "board", "ext", "blob"]
                .map(String::from)
                .to_vec(),
            externals: vec!["ext".into()],
            ..OsConfig::default()
        };
        assert_eq!(config.plan_inputs(), ["patches", "ext"]);
        let none = OsConfig {
            output: String::new(),
            inputs: vec!["kernel".into()],
            ..OsConfig::default()
        };
        assert!(none.plan_inputs().is_empty());
    }

    /// The host tools take the plan's trees and those a global symbol
    /// names; not the kernel's, a bootloader's, a package's or the root
    /// filesystem's files.
    #[test]
    fn the_host_tools_take_the_plans_trees_and_those_global_symbols_name() {
        let config = OsConfig {
            output: String::new(),
            fragments: vec![ConfigFragment {
                name: "f".into(),
                text: "BR2_GLOBAL_PATCH_DIR=\"@patches@\"\n\
                       BR2_LINUX_KERNEL_CUSTOM_DTS_PATH=\"@kernel@/a.dts\"\n\
                       BR2_TARGET_UBOOT_CUSTOM_TARBALL_LOCATION=\"@boot@\"\n\
                       BR2_ROOTFS_OVERLAY=\"@files0@ @files1@\"\n\
                       BR2_PACKAGE_FOO_CONFIG=\"@pkg@/foo.conf\"\n\
                       # BR2_A_UNSET=\"@unset@\" is not set\n\
                       BR2_A_DATA=\"@data@\"\n"
                    .into(),
            }],
            inputs: [
                "kernel", "patches", "boot", "files0", "files1", "pkg", "unset", "data", "ext",
            ]
            .map(String::from)
            .to_vec(),
            externals: vec!["ext".into()],
            ..OsConfig::default()
        };
        assert_eq!(config.host_inputs(), ["patches", "data", "ext"]);
    }

    fn config() -> OsConfig {
        OsConfig {
            output: String::new(),
            fragments: Vec::new(),
            inputs: vec!["linux".into(), "files".into()],
            overrides: vec![SourceOverride {
                package: "LINUX".into(),
                input: "linux".into(),
            }],
            externals: vec!["files".into()],
            kernel_contracts: Vec::new(),
            removed_accounts: Vec::new(),
        }
    }

    #[test]
    fn a_config_whose_names_all_resolve_is_fine() {
        assert_eq!(config().check(), Ok(()));
    }

    #[test]
    fn an_override_of_no_input_is_an_error() {
        let mut c = config();
        c.overrides[0].input = "u-boot".into();
        assert_eq!(
            c.check(),
            Err("the override of LINUX names no input \"u-boot\"".into())
        );
    }

    #[test]
    fn an_input_named_twice_is_an_error() {
        let mut c = config();
        c.inputs.push("linux".into());
        assert_eq!(c.check(), Err("the input \"linux\" is named twice".into()));
    }

    #[test]
    fn a_package_not_in_make_form_is_an_error() {
        let mut c = config();
        c.overrides[0].package = "linux".into();
        assert!(c.check().expect_err("lowercase").contains("make's form"));
    }

    #[test]
    fn an_external_of_no_input_is_an_error() {
        let mut c = config();
        c.externals = vec!["nothing".into()];
        assert!(
            c.check()
                .expect_err("external")
                .contains("an external tree")
        );
    }
}
