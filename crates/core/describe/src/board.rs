//! The board file: what the hardware is and what it needs to boot.
//!
//! A board file may extend one family file, which has the same format and
//! extends nothing. The board's keys win: a table is merged key by key, and
//! any other value the board sets (a list too) replaces the family's. Paths
//! stay relative to the file they are written in.

use crate::common::{
    ExtraBootFile, FileRef, Mode, RelPath, SizeText, Source, check_extra_boot_files, check_source,
    merge_extra_boot_files, resolve_sources,
};
use crate::{Error, read};
use gaia_lock::Want;
use gaia_types::{Arch, Os, PartitionRole, Size, Target};
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A board, its family file merged in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Board {
    /// The board file.
    pub file: PathBuf,
    /// The family file it extends.
    pub family: Option<PathBuf>,
    pub name: String,
    pub description: Option<String>,
    pub target: Target,
    /// Optional explicit target triple from `[target].triple` (for example,
    /// `riscv32imac-unknown-none-elf`), used by builders when a component does
    /// not name its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    pub sources: BTreeMap<String, Source>,
    pub kernel: Option<Kernel>,
    pub bootloader: Option<Bootloader>,
    /// Files installed into the image as the board needs them (radio and
    /// GPU firmware).
    pub firmware: Vec<Firmware>,
    /// Partitions the board needs whatever the layout: the bootloader's raw
    /// area, its environment.
    pub partitions: Vec<PartitionNeed>,
    /// The disk image's partition table, for a board written as one disk.
    pub disk: Option<Disk>,
    pub flash: Option<Flash>,
    /// How the board's own boot firmware starts a system, where it has one.
    pub boot: Option<Boot>,
    /// Files that describe this board to other programs, by the name their
    /// reader gives them. A component installs one, or generates from one,
    /// by that name: the same file for every use.
    pub descriptions: BTreeMap<String, RelPath>,
}

/// The board's boot firmware.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Boot {
    /// The firmware's kind, by the name the programs that read its boot
    /// files give it (`rpi-tryboot`). A layout or a kernel contract is read
    /// for this name.
    pub firmware: Option<String>,
    /// Extra files placed into the board's boot partition (for example,
    /// board-level firmware update payloads), merged from family to board by
    /// destination path `to`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_files: Vec<ExtraBootFile>,
}

/// The kernel image forms a board can state, and the Buildroot option that
/// makes each.
pub const KERNEL_IMAGES: [(&str, &str); 6] = [
    ("Image", "BR2_LINUX_KERNEL_IMAGE"),
    ("Image.gz", "BR2_LINUX_KERNEL_IMAGEGZ"),
    ("zImage", "BR2_LINUX_KERNEL_ZIMAGE"),
    ("uImage", "BR2_LINUX_KERNEL_UIMAGE"),
    ("bzImage", "BR2_LINUX_KERNEL_BZIMAGE"),
    ("vmlinux", "BR2_LINUX_KERNEL_VMLINUX"),
];

/// The compilers a board's kernel can be built with: `gcc`, the
/// toolchain's (the default), or `llvm`, clang and the LLVM tools of
/// Gaia's pinned LLVM, with Rust (`[kernel] toolchain`).
pub const KERNEL_TOOLCHAINS: [&str; 2] = ["gcc", "llvm"];

/// The kernel: its source, configuration and device trees.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kernel {
    pub source: Option<String>,
    /// The in-tree defconfig the configuration starts from.
    pub defconfig: Option<String>,
    /// A complete kernel configuration the build starts from in place of a
    /// defconfig: a saved `.config`, beside the board file. Fragments are
    /// applied after it, and every line of it is held to the final
    /// configuration as a fragment's lines are.
    pub config: Option<RelPath>,
    /// Config fragments applied on top, in order.
    pub fragments: Option<Vec<RelPath>>,
    /// The device tree the board boots, in-tree (`rockchip/rk3566-board`).
    pub device_tree: Option<String>,
    /// A directory of the board's own device tree sources, built beside the
    /// in-tree ones.
    pub device_tree_dir: Option<RelPath>,
    /// Device tree overlays built and installed.
    pub overlays: Option<Vec<String>>,
    /// More in-tree device trees built and installed beside the one the
    /// board boots, by the same kind of name (`overlays/overlay_map`):
    /// plain device trees that the board's firmware reads, not overlays.
    /// They come out with the device trees. A board's list replaces its
    /// family's.
    pub extra_device_trees: Option<Vec<String>>,
    /// The drivers of the storage the board boots from, each as the
    /// kernel's `.config` writes it (`CONFIG_MMC_SDHCI_OF_DWCMSHC`). Where
    /// an image's boot path needs its storage built in (a root opened by an
    /// initramfs that loads no modules), every one must be `=y`. A board's
    /// list replaces its family's.
    pub storage_drivers: Option<Vec<String>>,
    /// The words every kernel command line of the board starts with: its
    /// console and the like, on one line. An image's recipe takes them as
    /// its input `cmdline-base`. A board's replace its family's.
    pub cmdline: Option<String>,
    /// The form of the kernel image the build makes, as the kernel's own
    /// build names it: `Image`, `Image.gz`, `zImage`, `uImage`, `bzImage`
    /// or `vmlinux`. The form the board's firmware loads: a fact of the
    /// board, not of a product. Unset: the architecture's usual form.
    pub image: Option<String>,
    /// The compilers the kernel is built with (see [`KERNEL_TOOLCHAINS`]):
    /// `gcc` (unset means it), or `llvm`: the kernel and its out-of-tree
    /// modules are built with `LLVM=1` from Gaia's pinned LLVM, with the
    /// pinned rustc, its standard library's source and bindgen, so the
    /// kernel's Rust support (`CONFIG_RUST`) is available to its
    /// configuration. It is stated once, here, for everything that reads
    /// the board. A board's replaces its family's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<String>,
    /// Patch series applied to the source before it is built, in order:
    /// each a patch file, or a directory of patches (its `series` order,
    /// or its `*.patch` files by name), beside the board file (`file`) or
    /// in one of its sources (`source` and `path`). Applied strictly
    /// (`patch -p1 --fuzz=0`). A board's list follows its family's: the
    /// family's entries are applied first, then the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patches: Option<Vec<FileRef>>,
    /// `false` on a board: its `patches` replace its family's, and with no
    /// `patches` the family's are dropped. Unset or `true`: they follow the
    /// family's. Only a board that extends a family states it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherit_patches: Option<bool>,
}

/// The bootloader: its source, configuration and the files it is built
/// with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bootloader {
    pub source: Option<String>,
    pub defconfig: Option<String>,
    pub fragments: Option<Vec<RelPath>>,
    /// Binary files the build takes in, by what they are to it (`tpl`).
    #[serde(default)]
    pub blobs: BTreeMap<String, FileRef>,
    pub trusted_firmware: Option<TrustedFirmware>,
    /// Patch series applied to the source before it is built, in order:
    /// each a patch file, or a directory of patches (its `series` order,
    /// or its `*.patch` files by name), beside the board file (`file`) or
    /// in one of its sources (`source` and `path`). Applied strictly
    /// (`patch -p1 --fuzz=0`). A board's list follows its family's: the
    /// family's entries are applied first, then the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patches: Option<Vec<FileRef>>,
    /// `false` on a board: its `patches` replace its family's, and with no
    /// `patches` the family's are dropped. Unset or `true`: they follow the
    /// family's. Only a board that extends a family states it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherit_patches: Option<bool>,
    /// `true`: U-Boot's console also goes to a USB CDC ACM gadget, from its
    /// preboot command on, so a host with no serial cable sees the board
    /// reach the bootloader. Gaia adds its own patches (the boot never
    /// waits on a host, and the gadget stops before the OS starts) and a
    /// config fragment, after the board's. They are written for one U-Boot
    /// commit, and a lock with another is refused. Unset: U-Boot is built
    /// as without it. A board's value replaces its family's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usb_sign_of_life: Option<bool>,
    /// Files of another source copied over the bootloader's source before
    /// its patches apply: the ones the keep list names, nothing else. A
    /// board's replaces its family's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay: Option<Overlay>,
}

/// Files of a second source laid over a source tree: those under `path` in
/// `source` that the keep list `keep` (a file beside the board file: a path
/// or glob a line, `#` comments) names, each at its path relative to `path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    /// One of the board's sources, by name.
    pub source: String,
    /// The directory in it the overlay is; empty or unset: the whole source.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// The keep list.
    pub keep: RelPath,
}

/// Trusted firmware built for the bootloader to carry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedFirmware {
    pub source: Option<String>,
    pub platform: Option<String>,
    /// Patch series applied to the source before it is built, in order:
    /// each a patch file, or a directory of patches (its `series` order,
    /// or its `*.patch` files by name), beside the board file (`file`) or
    /// in one of its sources (`source` and `path`). Applied strictly
    /// (`patch -p1 --fuzz=0`). A board's list follows its family's: the
    /// family's entries are applied first, then the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patches: Option<Vec<FileRef>>,
    /// `false` on a board: its `patches` replace its family's, and with no
    /// `patches` the family's are dropped. Unset or `true`: they follow the
    /// family's. Only a board that extends a family states it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherit_patches: Option<bool>,
}

/// One firmware file put into the image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Firmware {
    pub from: FileRef,
    /// Where it goes in the image: an absolute path.
    pub to: String,
    pub mode: Option<Mode>,
}

/// The partition table of the board's disk image.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    /// `gpt` or `mbr`.
    pub scheme: Option<Scheme>,
    /// The first byte a partition may use. Unset: 1 MiB.
    pub first: Option<SizeText>,
    /// Partitions start on multiples of this. Unset: 1 MiB.
    pub alignment: Option<SizeText>,
    /// The disk's size. Unset: as large as its partitions.
    pub size: Option<SizeText>,
}

/// A partition table's scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    Gpt,
    Mbr,
}

/// A partition the board needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartitionNeed {
    pub name: String,
    pub role: PartitionRole,
    /// Where it starts, when the boot ROM or bootloader needs it there.
    pub offset: Option<SizeText>,
    /// Bytes, or `"fit"`: a data partition sized from what the build puts in
    /// it, the smallest ext4 that holds the tree, plus `margin`.
    pub size: Option<PartitionSize>,
    /// With `size = "fit"`: room added to the fitted filesystem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<SizeText>,
    /// With `size = "fit"`: the most the partition may be. The data run's
    /// `@data-size@` is this number, the room its tool may fill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<SizeText>,
    /// The partition table's type: a GPT type GUID or an MBR type byte.
    #[serde(rename = "type")]
    pub table_type: Option<String>,
    /// Whether the partition table lists it. A raw bootloader area is not.
    #[serde(default = "yes")]
    pub in_table: bool,
    /// For an area outside the table: the file written there, by its name
    /// in the OS's bootloader output (`u-boot-rockchip.bin`).
    pub content: Option<String>,
    /// For an area outside the table with `content`: how that file is made
    /// into what the ROM, SPL or U-Boot reads, by `gaia.firmware.k230`:
    /// `k230-first-stage` (the SPL: the K230 header over it), `k230-u-boot`
    /// (U-Boot's `u-boot.bin`: priv gzip, a uImage, then the K230 header) or
    /// `opensbi-uimage` (OpenSBI's `fw_jump.bin`: a uImage, no K230 header).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap: Option<String>,
    /// For an area outside the table, instead of `content`: a file beside this
    /// description (`assets/u-boot-env.bin`), written there as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<RelPath>,
}

/// A partition's size in the board's layout: bytes, or sized from its
/// contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionSize {
    Bytes(Size),
    /// `"fit"`: the smallest filesystem that holds what the build puts in it.
    Fit,
}

impl PartitionSize {
    /// The bytes, when the board gives them.
    pub fn bytes(self) -> Option<Size> {
        match self {
            PartitionSize::Bytes(size) => Some(size),
            PartitionSize::Fit => None,
        }
    }
}

impl Serialize for PartitionSize {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            PartitionSize::Bytes(size) => size.serialize(serializer),
            PartitionSize::Fit => serializer.serialize_str("fit"),
        }
    }
}

impl<'de> Deserialize<'de> for PartitionSize {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Bytes(u64),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Bytes(bytes) => Ok(PartitionSize::Bytes(Size(bytes))),
            Raw::Text(text) if text.trim() == "fit" => Ok(PartitionSize::Fit),
            Raw::Text(text) => crate::common::parse_size(&text)
                .map(|size| PartitionSize::Bytes(Size(size)))
                .ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "`{text}` is not a size; write bytes, a number with K, M, G or T, or \"fit\""
                    ))
                }),
        }
    }
}

/// The `wrap` values a partition may take.
pub const WRAP_KINDS: [&str; 3] = ["k230-first-stage", "k230-u-boot", "opensbi-uimage"];

fn yes() -> bool {
    true
}

/// How the board is written to. Gaia does not use these values; they are
/// data for the tool that flashes the board.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flash {
    /// The ways it can be written (`sd-card`, `maskrom`, `usb-boot`).
    pub methods: Option<Vec<String>>,
    /// Files a method needs, by name.
    #[serde(default)]
    pub files: BTreeMap<String, FileRef>,
    /// The address the flashing tool loads its program at. TOML integers
    /// are signed, so a negative value is refused; hex (`0x80360000`) reads.
    #[serde(default, deserialize_with = "non_negative")]
    pub load_address: Option<u64>,
    /// The medium the image is written to.
    pub medium: Option<Medium>,
}

/// The medium a board's image is written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Medium {
    Sd,
    Emmc,
    SpiNand,
    SpiNor,
}

impl Medium {
    /// The medium as a board file writes it (`spi-nand`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Sd => "sd",
            Self::Emmc => "emmc",
            Self::SpiNand => "spi-nand",
            Self::SpiNor => "spi-nor",
        }
    }
}

/// A whole number of 0 or more, read from a TOML integer.
fn non_negative<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    match Option::<i64>::deserialize(deserializer)? {
        None => Ok(None),
        Some(value) => u64::try_from(value).map(Some).map_err(|_| {
            de::Error::custom(format!("`{value}` is negative; an address is 0 or more"))
        }),
    }
}

/// One file as written: a board or a family.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoardFile {
    #[allow(dead_code)]
    version: i64,
    extends: Option<RelPath>,
    name: Option<String>,
    description: Option<String>,
    target: Option<TargetText>,
    #[serde(default)]
    sources: BTreeMap<String, Source>,
    kernel: Option<Kernel>,
    bootloader: Option<Bootloader>,
    firmware: Option<Vec<Firmware>>,
    partitions: Option<Vec<PartitionNeed>>,
    disk: Option<Disk>,
    flash: Option<Flash>,
    boot: Option<Boot>,
    #[serde(default)]
    descriptions: BTreeMap<String, RelPath>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetText {
    arch: Option<Arch>,
    cpu: Option<String>,
    os: Option<Os>,
    triple: Option<String>,
}

impl Board {
    /// Reads the board file at `path`, and the family file it extends.
    pub fn read(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let board = read_file(path)?;
        let (family, family_path) = match &board.extends {
            None => (None, None),
            Some(extends) => {
                let family_path = extends.0.clone();
                let family = read_file(&family_path)?;
                if family.extends.is_some() {
                    return Err(Error::new(
                        &family_path,
                        "extends",
                        "a family file extends nothing; only a board extends, once",
                    ));
                }
                (Some(family), Some(family_path))
            }
        };
        let mut sources = family
            .as_ref()
            .map(|f| f.sources.clone())
            .unwrap_or_default();
        sources.extend(board.sources.clone());
        if let (Some(family), Some(family_path)) = (&family, &family_path) {
            check_refs(family_path, family, &sources)?;
            // A U-Boot defconfig sets a board's pins and their voltages: a
            // board that named none would silently get its family's, which
            // is another board's. So a family states none.
            if family
                .bootloader
                .as_ref()
                .is_some_and(|boot| boot.defconfig.is_some())
            {
                return Err(Error::new(
                    family_path,
                    "bootloader.defconfig",
                    "a family states no U-Boot defconfig: it carries a board's pin and voltage setup, so each board names its own",
                ));
            }
        }
        check_refs(path, &board, &sources)?;
        check_patch_lists(path, &board, family_path.as_deref().zip(family.as_ref()))?;
        let merged = match family {
            Some(family) => merge(board, family),
            None => board,
        };
        let name = merged
            .name
            .ok_or_else(|| Error::new(path, "name", "missing"))?;
        let target = merged.target.unwrap_or_default();
        if let Some(triple) = target.triple.as_deref() {
            crate::common::rust_triple(triple)
                .map_err(|why| Error::new(path, "target.triple", why))?;
        }
        let target_triple = target.triple;
        let target = Target {
            arch: target
                .arch
                .ok_or_else(|| Error::new(path, "target.arch", "missing"))?,
            cpu: target.cpu,
            os: target.os.unwrap_or(Os::Linux),
        };
        Ok(Self {
            file: path.to_path_buf(),
            family: family_path,
            name,
            description: merged.description,
            target,
            target_triple,
            sources,
            kernel: merged.kernel,
            bootloader: merged.bootloader,
            firmware: merged.firmware.unwrap_or_default(),
            partitions: merged.partitions.unwrap_or_default(),
            disk: match merged.disk {
                Some(disk) if disk.scheme.is_none() => {
                    return Err(Error::new(path, "disk.scheme", "missing: `gpt` or `mbr`"));
                }
                disk => disk,
            },
            flash: merged.flash,
            boot: merged.boot,
            descriptions: merged.descriptions,
        })
    }

    /// What the lock must hold for the board's sources, named
    /// `<board>.<source>`.
    pub fn wants(&self) -> Vec<(String, Want)> {
        self.sources
            .iter()
            .flat_map(|(name, source)| source.wants(&format!("{}.{name}", self.name)))
            .collect()
    }
}

/// Checks a family file alone: its keys, that it extends nothing, and the
/// sources it names itself. A board that extends it is checked with it.
pub(crate) fn check_family(path: &Path) -> Result<(), Error> {
    let family = read_file(path)?;
    if family.extends.is_some() {
        return Err(Error::new(
            path,
            "extends",
            "a family file extends nothing; only a board extends, once",
        ));
    }
    check_refs(path, &family, &family.sources)
}

/// Reads one file and resolves its paths against its directory.
fn read_file(path: &Path) -> Result<BoardFile, Error> {
    let mut file: BoardFile = read::read(path)?;
    let dir = path.parent().unwrap_or(Path::new(""));
    let each = |paths: &mut Option<Vec<RelPath>>| {
        for path in paths.iter_mut().flatten() {
            path.resolve(dir);
        }
    };
    if let Some(extends) = &mut file.extends {
        extends.resolve(dir);
    }
    resolve_sources(&mut file.sources, dir);
    crate::dockerfile::check(path, &mut file.sources)?;
    // A source's objects are for a component's make build; a board's
    // sources are read by Gaia's own steps, as trees.
    if let Some((name, _)) = file
        .sources
        .iter()
        .find(|(_, source)| matches!(source, Source::Git { objects: true, .. }))
    {
        return Err(Error::new(
            path,
            format!("sources.{name}.objects"),
            "only a component's source has `objects`, for its make build",
        ));
    }
    if let Some(kernel) = &mut file.kernel {
        each(&mut kernel.fragments);
        if let Some(config) = &mut kernel.config {
            config.resolve(dir);
        }
        if let Some(path) = &mut kernel.device_tree_dir {
            path.resolve(dir);
        }
        for patch in kernel.patches.iter_mut().flatten() {
            patch.resolve(dir);
        }
    }
    if let Some(bootloader) = &mut file.bootloader {
        each(&mut bootloader.fragments);
        for blob in bootloader.blobs.values_mut() {
            blob.resolve(dir);
        }
        for patch in bootloader.patches.iter_mut().flatten() {
            patch.resolve(dir);
        }
        if let Some(overlay) = &mut bootloader.overlay {
            overlay.keep.resolve(dir);
        }
        if let Some(tf) = &mut bootloader.trusted_firmware {
            for patch in tf.patches.iter_mut().flatten() {
                patch.resolve(dir);
            }
        }
    }
    for firmware in file.firmware.iter_mut().flatten() {
        firmware.from.resolve(dir);
    }
    if let Some(boot) = &mut file.boot {
        for extra in &mut boot.extra_files {
            extra.from.resolve(dir);
        }
    }
    for need in file.partitions.iter_mut().flatten() {
        if let Some(file) = &mut need.file {
            file.resolve(dir);
        }
    }
    if let Some(flash) = &mut file.flash {
        for file in flash.files.values_mut() {
            file.resolve(dir);
        }
    }
    for (name, description) in &mut file.descriptions {
        if !crate::common::is_input_name(name) {
            return Err(Error::new(
                path,
                format!("descriptions.{name}"),
                "a description's name is lowercase letters, digits and `-`",
            ));
        }
        description.resolve(dir);
    }
    let mut local: Vec<(String, &Path)> = Vec::new();
    for (name, description) in &file.descriptions {
        local.push((format!("descriptions.{name}"), description.path()));
    }
    if let Some(kernel) = &file.kernel {
        for (index, fragment) in kernel.fragments.iter().flatten().enumerate() {
            local.push((format!("kernel.fragments[{index}]"), fragment.path()));
        }
        if let Some(dir) = &kernel.device_tree_dir {
            local.push(("kernel.device_tree_dir".into(), dir.path()));
        }
        if let Some(config) = &kernel.config {
            local.push(("kernel.config".into(), config.path()));
        }
        for (index, patch) in kernel.patches.iter().flatten().enumerate() {
            if let FileRef::Local { file } = patch {
                local.push((format!("kernel.patches[{index}].file"), file.path()));
            }
        }
    }
    if let Some(bootloader) = &file.bootloader {
        for (index, fragment) in bootloader.fragments.iter().flatten().enumerate() {
            local.push((format!("bootloader.fragments[{index}]"), fragment.path()));
        }
        if let Some(overlay) = &bootloader.overlay {
            local.push(("bootloader.overlay.keep".into(), overlay.keep.path()));
        }
        for (name, blob) in &bootloader.blobs {
            if let FileRef::Local { file } = blob {
                local.push((format!("bootloader.blobs.{name}.file"), file.path()));
            }
        }
        let tf = bootloader.trusted_firmware.as_ref();
        for (key, patches) in [
            ("bootloader.patches", bootloader.patches.as_ref()),
            (
                "bootloader.trusted_firmware.patches",
                tf.and_then(|t| t.patches.as_ref()),
            ),
        ] {
            for (index, patch) in patches.into_iter().flatten().enumerate() {
                if let FileRef::Local { file } = patch {
                    local.push((format!("{key}[{index}].file"), file.path()));
                }
            }
        }
    }
    for (index, firmware) in file.firmware.iter().flatten().enumerate() {
        if let FileRef::Local { file } = &firmware.from {
            local.push((format!("firmware[{index}].from.file"), file.path()));
        }
    }
    for (name, file_ref) in file.flash.iter().flat_map(|flash| &flash.files) {
        if let FileRef::Local { file } = file_ref {
            local.push((format!("flash.files.{name}.file"), file.path()));
        }
    }
    for (key, local) in local {
        crate::common::check_exists(path, &key, local)?;
    }
    Ok(file)
}

/// Every source name `file` uses is one of `sources`, and every path it
/// installs to is absolute.
fn check_refs(
    path: &Path,
    file: &BoardFile,
    sources: &BTreeMap<String, Source>,
) -> Result<(), Error> {
    if let Some(triple) = file.target.as_ref().and_then(|t| t.triple.as_deref()) {
        crate::common::rust_triple(triple).map_err(|why| Error::new(path, "target.triple", why))?;
    }
    crate::common::check_rust_sources(path, &file.sources, false)?;
    let check = |key: &str, name: &str| check_source(path, key, name, sources.keys());
    let check_ref = |key: String, file_ref: &FileRef| match file_ref {
        FileRef::Input { .. } => Err(Error::new(
            path,
            key,
            "a named input is only for a component's install entry",
        )),
        FileRef::Description { .. } => Err(Error::new(
            path,
            key,
            "a board description is named by a component's install entry, not by the board",
        )),
        FileRef::Generated { .. } => Err(Error::new(
            path,
            key,
            "a generated file is named by a component's install entry, not by the board",
        )),
        _ => match file_ref.source() {
            Some(name) => check(&format!("{key}.source"), name),
            None => Ok(()),
        },
    };
    if let Some(name) = file.kernel.as_ref().and_then(|k| k.source.as_deref()) {
        check("kernel.source", name)?;
    }
    if let Some(image) = file.kernel.as_ref().and_then(|k| k.image.as_deref())
        && !KERNEL_IMAGES.iter().any(|(name, _)| *name == image)
    {
        return Err(Error::new(
            path,
            "kernel.image",
            format!(
                "`{image}` is not a kernel image form; the forms are {}",
                KERNEL_IMAGES
                    .iter()
                    .map(|(name, _)| *name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    if let Some(toolchain) = file.kernel.as_ref().and_then(|k| k.toolchain.as_deref())
        && !KERNEL_TOOLCHAINS.contains(&toolchain)
    {
        return Err(Error::new(
            path,
            "kernel.toolchain",
            format!(
                "`{toolchain}` is not a kernel toolchain; the toolchains are {}",
                KERNEL_TOOLCHAINS.join(", ")
            ),
        ));
    }
    if let Some(words) = file.kernel.as_ref().and_then(|k| k.cmdline.as_deref())
        && words.contains(['\n', '\r'])
    {
        return Err(Error::new(
            path,
            "kernel.cmdline",
            "more than one line; a kernel command line is one",
        ));
    }
    if let Some(bootloader) = &file.bootloader {
        if let Some(name) = &bootloader.source {
            check("bootloader.source", name)?;
        }
        if let Some(name) = bootloader
            .trusted_firmware
            .as_ref()
            .and_then(|t| t.source.as_deref())
        {
            check("bootloader.trusted_firmware.source", name)?;
        }
        for (blob, file_ref) in &bootloader.blobs {
            check_ref(format!("bootloader.blobs.{blob}"), file_ref)?;
        }
        let tf = bootloader.trusted_firmware.as_ref();
        for (key, patches) in [
            ("bootloader.patches", bootloader.patches.as_ref()),
            (
                "bootloader.trusted_firmware.patches",
                tf.and_then(|t| t.patches.as_ref()),
            ),
        ] {
            for (index, file_ref) in patches.into_iter().flatten().enumerate() {
                check_ref(format!("{key}[{index}]"), file_ref)?;
            }
        }
    }
    for (index, file_ref) in file
        .kernel
        .iter()
        .flat_map(|k| k.patches.iter().flatten())
        .enumerate()
    {
        check_ref(format!("kernel.patches[{index}]"), file_ref)?;
    }
    for (index, need) in file.partitions.iter().flatten().enumerate() {
        let fit = need.size == Some(PartitionSize::Fit);
        for (field, given) in [
            ("margin", need.margin.is_some()),
            ("max", need.max.is_some()),
        ] {
            if given && !fit {
                return Err(Error::new(
                    path,
                    format!("partitions[{index}].{field}"),
                    format!(
                        "partition '{}': a {field} is for a partition sized from its contents (`size = \"fit\"`)",
                        need.name
                    ),
                ));
            }
        }
        if fit && !need.in_table {
            return Err(Error::new(
                path,
                format!("partitions[{index}].size"),
                format!(
                    "area '{}' is outside the table; only a partition the build fills is sized from its contents",
                    need.name
                ),
            ));
        }
        if let (Some(margin), Some(max)) = (need.margin, need.max)
            && margin.0.0 >= max.0.0
        {
            return Err(Error::new(
                path,
                format!("partitions[{index}].max"),
                format!(
                    "partition '{}': max {} leaves no room past the margin of {}",
                    need.name, max.0.0, margin.0.0
                ),
            ));
        }
        if let Some(beside) = &need.file {
            let key = format!("partitions[{index}].file");
            if need.content.is_some() {
                return Err(Error::new(
                    path,
                    key,
                    format!("area '{}' gives `file` or `content`, not both", need.name),
                ));
            }
            if need.in_table {
                return Err(Error::new(
                    path,
                    key,
                    format!(
                        "area '{}' is in the table; a file is written only to an area outside it (`in_table = false`)",
                        need.name
                    ),
                ));
            }
            if need.wrap.is_some() {
                return Err(Error::new(
                    path,
                    key,
                    format!(
                        "area '{}': a `wrap` applies to the bootloader's file; a board file is written as it is",
                        need.name
                    ),
                ));
            }
            if !beside.path().is_file() {
                return Err(Error::new(
                    path,
                    key,
                    format!("area '{}': no file {}", need.name, beside.path().display()),
                ));
            }
        }
        if let Some(wrap) = &need.wrap {
            if !WRAP_KINDS.contains(&wrap.as_str()) {
                return Err(Error::new(
                    path,
                    format!("partitions[{index}].wrap"),
                    format!("'{wrap}' is not a wrap kind: use {}", WRAP_KINDS.join(", ")),
                ));
            }
            if need.content.is_none() || need.in_table {
                return Err(Error::new(
                    path,
                    format!("partitions[{index}].wrap"),
                    "a wrap applies to an area outside the table that names its `content`",
                ));
            }
        }
        if need.content.is_none() {
            continue;
        }
        if need.in_table {
            return Err(Error::new(
                path,
                format!("partitions[{index}].content"),
                "only an area outside the table (`in_table = false`) names its content; a partition's content comes from the recipe",
            ));
        }
        if need.offset.is_none() {
            return Err(Error::new(
                path,
                format!("partitions[{index}].offset"),
                "missing: an area outside the table is written at its offset",
            ));
        }
    }
    for (index, firmware) in file.firmware.iter().flatten().enumerate() {
        check_ref(format!("firmware[{index}].from"), &firmware.from)?;
        if !firmware.to.starts_with('/') {
            return Err(Error::new(
                path,
                format!("firmware[{index}].to"),
                "a path in the image is absolute",
            ));
        }
    }
    if let Some(boot) = &file.boot {
        check_extra_boot_files(path, "boot.extra_files", &boot.extra_files, sources.keys())?;
    }
    if let Some(flash) = &file.flash {
        for (name, file_ref) in &flash.files {
            check_ref(format!("flash.files.{name}"), file_ref)?;
        }
    }
    Ok(())
}

/// A board's patch list with its family's: the family's entries first, then
/// the board's. With `inherit` false the board's alone, which may be none.
fn join_patches(
    board: Option<Vec<FileRef>>,
    family: Option<Vec<FileRef>>,
    inherit: Option<bool>,
) -> Option<Vec<FileRef>> {
    if inherit == Some(false) {
        return board;
    }
    match (family, board) {
        (Some(mut all), Some(board)) => {
            all.extend(board);
            Some(all)
        }
        (family, board) => board.or(family),
    }
}

/// The three patch lists of a board file with their keys and `inherit_patches`.
type PatchLists<'a> = [(&'static str, Option<&'a Vec<FileRef>>, Option<bool>); 3];

fn patch_lists(file: &BoardFile) -> PatchLists<'_> {
    let kernel = file.kernel.as_ref();
    let bootloader = file.bootloader.as_ref();
    let tf = bootloader.and_then(|b| b.trusted_firmware.as_ref());
    [
        (
            "kernel",
            kernel.and_then(|k| k.patches.as_ref()),
            kernel.and_then(|k| k.inherit_patches),
        ),
        (
            "bootloader",
            bootloader.and_then(|b| b.patches.as_ref()),
            bootloader.and_then(|b| b.inherit_patches),
        ),
        (
            "bootloader.trusted_firmware",
            tf.and_then(|t| t.patches.as_ref()),
            tf.and_then(|t| t.inherit_patches),
        ),
    ]
}

/// What `inherit_patches` and a board's patch lists may not be: stated by a
/// family or by a board with no family, and an entry of the family's list
/// stated again by a board that inherits it (it would be applied twice).
fn check_patch_lists(
    path: &Path,
    board: &BoardFile,
    family: Option<(&Path, &BoardFile)>,
) -> Result<(), Error> {
    let Some((family_path, family)) = family else {
        for (key, _, inherit) in patch_lists(board) {
            if inherit.is_some() {
                return Err(Error::new(
                    path,
                    format!("{key}.inherit_patches"),
                    "this board extends no family, so it has no patches to inherit: remove the key",
                ));
            }
        }
        return Ok(());
    };
    for (key, _, inherit) in patch_lists(family) {
        if inherit.is_some() {
            return Err(Error::new(
                family_path,
                format!("{key}.inherit_patches"),
                "a family inherits nothing; only a board that extends it states this key",
            ));
        }
    }
    for ((key, mine, inherit), (_, theirs, _)) in
        patch_lists(board).into_iter().zip(patch_lists(family))
    {
        if inherit == Some(false) {
            continue;
        }
        for (index, entry) in mine.into_iter().flatten().enumerate() {
            if theirs.is_some_and(|theirs| theirs.contains(entry)) {
                return Err(Error::new(
                    path,
                    format!("{key}.patches[{index}]"),
                    format!(
                        "this entry is in the family's list ({}) already, and a board's patches follow its family's: remove it here, or set `inherit_patches = false` in [{key}] to replace the family's list",
                        family_path.display()
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// `board` over `family`.
fn merge(board: BoardFile, family: BoardFile) -> BoardFile {
    BoardFile {
        version: board.version,
        extends: board.extends,
        name: board.name.or(family.name),
        description: board.description.or(family.description),
        target: match (board.target, family.target) {
            (Some(b), Some(f)) => Some(TargetText {
                arch: b.arch.or(f.arch),
                cpu: b.cpu.or(f.cpu),
                os: b.os.or(f.os),
                triple: b.triple.or(f.triple),
            }),
            (b, f) => b.or(f),
        },
        sources: {
            let mut sources = family.sources;
            sources.extend(board.sources);
            sources
        },
        kernel: match (board.kernel, family.kernel) {
            (Some(b), Some(f)) => Some(Kernel {
                source: b.source.or(f.source),
                defconfig: b.defconfig.or(f.defconfig),
                fragments: b.fragments.or(f.fragments),
                device_tree: b.device_tree.or(f.device_tree),
                device_tree_dir: b.device_tree_dir.or(f.device_tree_dir),
                overlays: b.overlays.or(f.overlays),
                extra_device_trees: b.extra_device_trees.or(f.extra_device_trees),
                config: b.config.or(f.config),
                storage_drivers: b.storage_drivers.or(f.storage_drivers),
                cmdline: b.cmdline.or(f.cmdline),
                image: b.image.or(f.image),
                toolchain: b.toolchain.or(f.toolchain),
                patches: join_patches(b.patches, f.patches, b.inherit_patches),
                inherit_patches: None,
            }),
            (b, f) => b.or(f),
        },
        bootloader: match (board.bootloader, family.bootloader) {
            (Some(b), Some(f)) => Some(Bootloader {
                source: b.source.or(f.source),
                defconfig: b.defconfig.or(f.defconfig),
                fragments: b.fragments.or(f.fragments),
                blobs: {
                    let mut blobs = f.blobs;
                    blobs.extend(b.blobs);
                    blobs
                },
                patches: join_patches(b.patches, f.patches, b.inherit_patches),
                inherit_patches: None,
                usb_sign_of_life: b.usb_sign_of_life.or(f.usb_sign_of_life),
                overlay: b.overlay.or(f.overlay),
                trusted_firmware: match (b.trusted_firmware, f.trusted_firmware) {
                    (Some(b), Some(f)) => Some(TrustedFirmware {
                        source: b.source.or(f.source),
                        platform: b.platform.or(f.platform),
                        patches: join_patches(b.patches, f.patches, b.inherit_patches),
                        inherit_patches: None,
                    }),
                    (b, f) => b.or(f),
                },
            }),
            (b, f) => b.or(f),
        },
        firmware: board.firmware.or(family.firmware),
        partitions: board.partitions.or(family.partitions),
        boot: match (board.boot, family.boot) {
            (Some(b), Some(f)) => Some(Boot {
                firmware: b.firmware.or(f.firmware),
                extra_files: merge_extra_boot_files(f.extra_files, b.extra_files),
            }),
            (b, f) => b.or(f),
        },
        descriptions: {
            // By name: the board's file for a name replaces its family's.
            let mut all = family.descriptions;
            all.extend(board.descriptions);
            all
        },
        disk: match (board.disk, family.disk) {
            (Some(b), Some(f)) => Some(Disk {
                scheme: b.scheme.or(f.scheme),
                first: b.first.or(f.first),
                alignment: b.alignment.or(f.alignment),
                size: b.size.or(f.size),
            }),
            (b, f) => b.or(f),
        },
        flash: match (board.flash, family.flash) {
            (Some(b), Some(f)) => Some(Flash {
                methods: b.methods.or(f.methods),
                files: {
                    let mut files = f.files;
                    files.extend(b.files);
                    files
                },
                load_address: b.load_address.or(f.load_address),
                medium: b.medium.or(f.medium),
            }),
            (b, f) => b.or(f),
        },
    }
}
