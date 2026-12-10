//! The product file: which components go on which boards, the OS each
//! image is built on, which recipe lays out each image, and the size budget.
//!
//! A product may extend another product file (`extends = "<path>"`), which
//! may extend another in turn. The base is read first, its paths relative
//! to its own file; then the product adds to it:
//!
//! - `name` and `description`, when given, replace the base's;
//! - `[sources]` and `[components]` add names: a name the base has too is
//!   an error naming both files;
//! - an `[[images]]` entry named like one of the base's images adds to it:
//!   its lists (`components`, `data`, `initramfs`, `keep_setid`,
//!   `removed_accounts`, `keep_runtime_libs`, `prune_libs`, `assembled`)
//!   follow the base's, its `os.fragments` and `os.externals` are applied
//!   after the base's, its
//!   `budget` merges with the base's (`total` replaces when given;
//!   `partitions` and `components` keys merge and override one by one),
//!   `base_libs` replaces the base's, and
//!   `[images.settings]` keys replace the base's one by one. Its `board`,
//!   `recipe` and `os` provider and source are the base's and are not written
//!   again;
//! - an entry with any other name is a new image, written whole.
//!
//! The merged product is then checked as one. Its lock records each base as
//! `extends.<the base's name>`, with the digest of the base's description
//! files ([`Base`]), so a change to a base is a change to the lock.

use crate::common::{
    ExtraBootFile, FileRef, RelPath, SizeText, Source, check_extra_boot_files, check_rust_sources,
    check_source, merge_extra_boot_files, parse_size, relative, resolve_sources,
};
use crate::dockerfile::hex;
use crate::{Board, Component, Error, read};
use gaia_lock::Want;
use gaia_types::Size;
use serde::{Deserialize, Deserializer, Serialize, de};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A product file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Product {
    /// The product file. Not written in it.
    #[serde(skip)]
    pub file: PathBuf,
    #[serde(skip_serializing)]
    version: i64,
    pub name: String,
    pub description: Option<String>,
    /// Sources the product itself names: an image's OS source. Locked as
    /// `<product>.<source>`.
    #[serde(default)]
    pub sources: BTreeMap<String, Source>,
    /// The component files it uses, by the name the images use.
    #[serde(default)]
    pub components: BTreeMap<String, RelPath>,
    pub images: Vec<ImageSpec>,
    /// The product file it extends, when it extends one. Not written here:
    /// an extending file is read on its own (see the module).
    #[serde(skip)]
    pub extends: Option<PathBuf>,
    /// The products it extends, the nearest first. Empty for a product that
    /// extends none.
    #[serde(skip)]
    pub bases: Vec<Base>,
    /// The file that named each source and component (`sources.<name>`,
    /// `components.<name>`), for errors that name both files.
    #[serde(skip)]
    origins: BTreeMap<String, PathBuf>,
}

/// A product another product extends, as the lock records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    /// The name its own file gives it: locked as `extends.<name>`.
    pub name: String,
    /// Its product file.
    pub file: PathBuf,
    /// `sha256:<hex>` over its description files: its product file, the
    /// product files it extends in turn, and every component, board, family
    /// and OS fragment file it names, each by its path relative to its
    /// product file and the sha256 of its bytes. A component's own sources
    /// are locked on their own.
    pub digest: String,
}

/// One image: a board, what goes on it, and how it is laid out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageSpec {
    /// Names the image's outputs.
    pub name: String,
    /// The board file.
    pub board: RelPath,
    /// Names from `[components]`.
    #[serde(default)]
    pub components: Vec<String>,
    /// Names from `[components]` whose built trees fill the image's data
    /// partition: a recipe's `data` input.
    #[serde(default)]
    pub data: Vec<String>,
    /// Names from `[components]` whose installs make the image's initramfs
    /// tree, apart from its root filesystem: a recipe's `initramfs` input.
    /// A component is in one of the two trees, not both.
    #[serde(default)]
    pub initramfs: Vec<String>,
    /// The OS the image is built on. Unset: the recipe's inputs are only
    /// the components.
    pub os: Option<OsSpec>,
    /// The recipe that lays out the image.
    pub recipe: String,
    /// Size budgets for the image: total image size, per-partition caps, and
    /// per-component caps in the merged root (`budget = "64M"` or
    /// `[images.budget]` with `total`, `partitions`, `components`). The
    /// recipe's image output (its one `gaia:image` output; of several, the
    /// one no stage takes) is checked by `gaia.size.budget`, and a build over
    /// any cap fails, naming every item over budget and the largest
    /// contributors. Only for an image with an `os`.
    pub budget: Option<BudgetSpec>,
    /// Absolute paths in the image's EROFS root that keep their setuid and
    /// setgid bits. Every other such bit is cleared when the root is made,
    /// and each one cleared is reported; a listed path the root does not
    /// have, or one with no such bit, fails the build.
    #[serde(default)]
    pub keep_setid: Vec<String>,
    /// Users and groups of the OS's own users table (Buildroot's, made from
    /// its packages) that the image takes out of the root afterwards, in a
    /// post-fakeroot script say: each by name, with the reason. The build
    /// holds every other declared user and group to the root's `etc/passwd`
    /// and `etc/group`, and fails when one is missing; a name listed here
    /// must be declared by the table and must be gone from the root, so the
    /// list cannot go stale.
    #[serde(default)]
    pub removed_accounts: Vec<RemovedAccount>,
    /// Toolchain runtime libraries (libstdc++, libgomp, ...) the root keeps
    /// although no ELF file in it needs them: each with the reason, such as
    /// a program that loads it by name. The others of that fixed list are
    /// removed from an image's root when nothing in it links them, and each
    /// one removed or kept is reported. A name that is not on the list, or
    /// that the root does not have, fails the build.
    #[serde(default)]
    pub keep_runtime_libs: Vec<NamedLib>,
    /// The libraries the root promises to what is installed onto the image
    /// afterwards (add-ons that link the root's libraries), at a level. A
    /// promised toolchain runtime library is kept as if in
    /// `keep_runtime_libs`; the build fails when the root lacks one; and the
    /// lock records the promise, so a library leaves it only with a new
    /// level.
    pub base_libs: Option<BaseLibs>,
    /// Other libraries removed from the root under the same rule, only when
    /// no ELF file left in it needs them: each with the reason it is there
    /// unasked (a binding its package always builds, say). Applied with the
    /// runtime list in rounds, so a runtime only such a library needed goes
    /// after it. A library loaded by name at run time cannot be listed; one
    /// the root does not have fails the build.
    #[serde(default)]
    pub prune_libs: Vec<NamedLib>,
    /// Files in the root filesystem made of several owners' parts: the
    /// OS's file and components' `[[fragments]]`, concatenated in a stated
    /// order.
    #[serde(default)]
    pub assembled: Vec<Assembled>,
    /// Extra files placed into the image's boot partition (merged after the
    /// board's `[boot].extra_files` and across `extends`, replacing by `to`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_boot_files: Vec<ExtraBootFile>,
    /// The recipe's own settings: `gaia validate` checks their names and
    /// types; planning checks them whole, with any `--setting` added.
    #[serde(default)]
    pub settings: toml::Table,
}

/// Size budgets for an image: total image size, per-partition caps, and
/// per-component caps in the merged root filesystem.
///
/// Written either as a single size (`budget = "64M"`, meaning `total` alone)
/// or as a table (`[images.budget]` with `total`, `partitions`, and/or
/// `components`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BudgetSpec {
    /// The image's total size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<SizeText>,
    /// Each partition's maximum size, keyed by partition name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub partitions: BTreeMap<String, SizeText>,
    /// Each component's maximum size in the merged root (`os` or a component
    /// listed in `components`), keyed by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub components: BTreeMap<String, SizeText>,
}

impl BudgetSpec {
    /// True when none of `total`, `partitions` or `components` is set.
    pub fn is_empty(&self) -> bool {
        self.total.is_none() && self.partitions.is_empty() && self.components.is_empty()
    }

    /// Applies an extending product's budget onto this base budget: `total`
    /// replaces when set, and `partitions` and `components` merge key by key.
    pub fn merge(&mut self, addition: BudgetSpec) {
        if addition.total.is_some() {
            self.total = addition.total;
        }
        for (name, limit) in addition.partitions {
            self.partitions.insert(name, limit);
        }
        for (name, limit) in addition.components {
            self.components.insert(name, limit);
        }
    }
}

impl<'de> Deserialize<'de> for BudgetSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(deny_unknown_fields, default)]
        struct Table {
            total: Option<SizeText>,
            partitions: BTreeMap<String, SizeText>,
            components: BTreeMap<String, SizeText>,
        }
        struct Visit;
        impl<'de> de::Visitor<'de> for Visit {
            type Value = BudgetSpec;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(
                    "a size such as \"64M\", or a table `{ total, partitions, components }`",
                )
            }
            fn visit_u64<E: de::Error>(self, bytes: u64) -> Result<BudgetSpec, E> {
                Ok(BudgetSpec {
                    total: Some(SizeText(Size(bytes))),
                    ..BudgetSpec::default()
                })
            }
            fn visit_i64<E: de::Error>(self, bytes: i64) -> Result<BudgetSpec, E> {
                let bytes = u64::try_from(bytes)
                    .map_err(|_| E::custom(format!("`{bytes}` is not a size: must be >= 0")))?;
                self.visit_u64(bytes)
            }
            fn visit_str<E: de::Error>(self, text: &str) -> Result<BudgetSpec, E> {
                parse_size(text)
                    .map(|size| BudgetSpec {
                        total: Some(SizeText(Size(size))),
                        ..BudgetSpec::default()
                    })
                    .ok_or_else(|| {
                        E::custom(format!(
                            "`{text}` is not a size; write bytes, or a number with K, M, G or T"
                        ))
                    })
            }
            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<BudgetSpec, A::Error> {
                let table = Table::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(BudgetSpec {
                    total: table.total,
                    partitions: table.partitions,
                    components: table.components,
                })
            }
        }
        deserializer.deserialize_any(Visit)
    }
}

/// A user or group named in `[[images.removed_accounts]]`, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovedAccount {
    /// The user's or group's name, as the users table has it: `dbus`. A
    /// user and a group of one name are both meant.
    pub name: String,
    /// Why the image removes it.
    pub reason: String,
}

/// `[images.base_libs]`: what the image's root promises to what is
/// installed onto it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseLibs {
    /// The promise's level, from 1. Raised when a library leaves it.
    pub level: u32,
    /// The libraries, each `lib` and its name (`libstdc++`).
    pub libs: Vec<String>,
    /// Who relies on it: what installs onto the image and links these.
    pub reason: String,
    /// The level last in a release, set when one is cut. Until then the
    /// list changes freely; from then a library leaves the promise only
    /// with a new level, and this never goes back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<u32>,
}

/// A library named in `[[images.keep_runtime_libs]]` or
/// `[[images.prune_libs]]`, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedLib {
    /// The library's name without `.so` or a version: `libgomp`.
    pub lib: String,
    /// Why it is kept, or why it is in the root with nothing using it.
    pub reason: String,
}

/// One file assembled from parts (`[[images.assembled]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assembled {
    /// The file: an absolute path in the image.
    pub path: String,
    /// Whose parts it is made of, in this order: names from the image's
    /// `components` whose `[[fragments]]` give this file, and `os` for the
    /// file as the OS's tree has it. Each part named once; a part not
    /// named, and a name with no part, are errors.
    pub order: Vec<String>,
    /// Which whitespace-separated field of a rule names it, from 1; 0
    /// compares whole rules. A rule is a line that is neither blank nor a
    /// comment (`#`). Two rules of the same name, in one part or two, are
    /// an error: the file's reader would act on one of them only.
    #[serde(default = "first_field")]
    pub rule_key: u32,
}

fn first_field() -> u32 {
    1
}

/// The OS an image is built on: its provider, the provider's source and
/// the image's own config fragments. The board's kernel and bootloader are
/// added to it when the graph is planned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OsSpec {
    pub provider: OsProvider,
    /// A source from the product's `[sources]`: the provider's own tree.
    pub source: String,
    /// The provider's config fragments, applied in order after what the
    /// board gives.
    #[serde(default)]
    pub fragments: Vec<RelPath>,
    /// External provider trees (`BR2_EXTERNAL` for Buildroot), applied in
    /// order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub externals: Vec<RelPath>,
}

/// Who builds an image's OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OsProvider {
    Buildroot,
}

/// A product and every file it names, read.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub product: Product,
    /// By board file.
    pub boards: BTreeMap<PathBuf, Board>,
    /// By the product's name for each.
    pub components: BTreeMap<String, Component>,
}

impl Product {
    /// Reads the product file at `path`, and the product files it extends,
    /// without the other files it names.
    pub fn read(path: impl AsRef<Path>) -> Result<Self, Error> {
        read_chain(path.as_ref(), &mut Vec::new())
    }

    /// Joins every path written in it to `dir`, its file's directory.
    fn resolve(&mut self, dir: &Path) {
        resolve_sources(&mut self.sources, dir);
        for component in self.components.values_mut() {
            component.resolve(dir);
        }
        for image in &mut self.images {
            image.board.resolve(dir);
            if let Some(os) = &mut image.os {
                for fragment in &mut os.fragments {
                    fragment.resolve(dir);
                }
                for external in &mut os.externals {
                    external.resolve(dir);
                }
            }
            for extra in &mut image.extra_boot_files {
                extra.from.resolve(dir);
            }
        }
    }

    /// Checks it whole: its sources, and each image's names and lists.
    /// Errors name its own file.
    fn check(&self) -> Result<(), Error> {
        let path = self.file.as_path();
        check_rust_sources(path, &self.sources, false)?;
        let known: Vec<String> = self.components.keys().cloned().collect();
        let mut names = std::collections::BTreeSet::new();
        for (index, image) in self.images.iter().enumerate() {
            if let Some(os) = &image.os {
                check_source(
                    path,
                    &format!("images[{index}].os.source"),
                    &os.source,
                    self.sources.keys(),
                )?;
            }
            if !names.insert(image.name.clone()) {
                return Err(Error::new(
                    path,
                    format!("images[{index}].name"),
                    format!("`{}` names another image too", image.name),
                ));
            }
            check_extra_boot_files(
                path,
                &format!("images[{index}].extra_boot_files"),
                &image.extra_boot_files,
                self.sources.keys(),
            )?;
            if let Some(at) = image
                .initramfs
                .iter()
                .position(|name| image.components.contains(name))
            {
                return Err(Error::new(
                    path,
                    format!("images[{index}].initramfs[{at}]"),
                    format!(
                        "`{}` is in `components` too; a component is in the root filesystem or in the initramfs, not both",
                        image.initramfs[at]
                    ),
                ));
            }
            let mut kept = std::collections::BTreeSet::new();
            for (at, keep) in image.keep_setid.iter().enumerate() {
                let fault = if !keep.starts_with('/') || keep.len() < 2 {
                    Some("is not an absolute path in the image")
                } else if keep.chars().any(char::is_whitespace) {
                    Some("has whitespace, which no path kept may have")
                } else if keep.split('/').any(|part| part == ".." || part == ".") {
                    Some("has a `.` or `..` part; give the path itself")
                } else if !kept.insert(keep.trim_end_matches('/')) {
                    Some("is listed twice")
                } else {
                    None
                };
                if let Some(fault) = fault {
                    return Err(Error::new(
                        path,
                        format!("images[{index}].keep_setid[{at}]"),
                        format!("`{keep}` {fault}"),
                    ));
                }
            }
            let mut accounts = std::collections::BTreeSet::new();
            for (at, account) in image.removed_accounts.iter().enumerate() {
                let name = &account.name;
                let plain = !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                    && name != "-";
                let fault = if !plain {
                    Some(format!("`{name}` is not a user's or group's name"))
                } else if account.reason.trim().is_empty() {
                    Some(format!("`{name}` has no reason; say why in `reason`"))
                } else if image.os.is_none() {
                    Some(format!(
                        "this image has no `os`, so no users table declares `{name}`: remove removed_accounts"
                    ))
                } else if !accounts.insert(name.as_str()) {
                    Some(format!("`{name}` is listed twice"))
                } else {
                    None
                };
                if let Some(fault) = fault {
                    return Err(Error::new(
                        path,
                        format!("images[{index}].removed_accounts[{at}]"),
                        fault,
                    ));
                }
            }
            let mut libs = std::collections::BTreeSet::new();
            for (list, named) in [
                ("keep_runtime_libs", &image.keep_runtime_libs),
                ("prune_libs", &image.prune_libs),
            ] {
                for (at, named) in named.iter().enumerate() {
                    let lib = &named.lib;
                    let plain = lib.len() > 3
                        && lib.starts_with("lib")
                        && !lib.contains(".so")
                        && lib.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'.')
                        });
                    let fault = if !plain {
                        Some(format!(
                            "`{lib}` is not a library's name: `lib` and its name, with no `.so` and no version (`libgomp`)"
                        ))
                    } else if named.reason.trim().is_empty() {
                        Some(format!("`{lib}` has no reason; say why in `reason`"))
                    } else if !libs.insert(lib.as_str()) {
                        Some(format!(
                            "`{lib}` is listed twice (in `keep_runtime_libs` and `prune_libs` together)"
                        ))
                    } else {
                        None
                    };
                    if let Some(fault) = fault {
                        return Err(Error::new(
                            path,
                            format!("images[{index}].{list}[{at}]"),
                            fault,
                        ));
                    }
                }
            }
            if let Some(promise) = &image.base_libs {
                let key = format!("images[{index}].base_libs");
                let mut seen = std::collections::BTreeSet::new();
                let fault = if promise.level == 0 {
                    Some(("level", "a level counts from 1".to_string()))
                } else if promise
                    .released
                    .is_some_and(|r| r == 0 || r > promise.level)
                {
                    Some((
                        "released",
                        format!(
                            "the level last released counts from 1 and is at most `level` ({})",
                            promise.level
                        ),
                    ))
                } else if promise.reason.trim().is_empty() {
                    Some(("reason", "say who relies on the promise".to_string()))
                } else if promise.libs.is_empty() {
                    Some(("libs", "a promise names at least one library".to_string()))
                } else {
                    promise.libs.iter().find_map(|lib| {
                        if !gaia_lock::is_promise_name(lib) {
                            Some(("libs", format!(
                                "`{lib}` is not a library's name: `lib` and its name, or the loader's, `ld-` and its name, with no `.so` and no version (`libstdc++`, `ld-linux-aarch64`)"
                            )))
                        } else if !seen.insert(lib.as_str()) {
                            Some(("libs", format!("`{lib}` is listed twice")))
                        } else {
                            None
                        }
                    })
                };
                if let Some((field, fault)) = fault {
                    return Err(Error::new(path, format!("{key}.{field}"), fault));
                }
                if let Some(at) = image
                    .prune_libs
                    .iter()
                    .position(|n| promise.libs.contains(&n.lib))
                {
                    return Err(Error::new(
                        path,
                        format!("images[{index}].prune_libs[{at}]"),
                        format!(
                            "`{}` is promised in `base_libs`, and a promised library stays in the root",
                            image.prune_libs[at].lib
                        ),
                    ));
                }
            }
            let mut assembled = std::collections::BTreeSet::new();
            for (at, file) in image.assembled.iter().enumerate() {
                let key = format!("images[{index}].assembled[{at}]");
                let to = &file.path;
                if !to.starts_with('/')
                    || to.ends_with('/')
                    || to
                        .split('/')
                        .skip(1)
                        .any(|part| part.is_empty() || part == "." || part == "..")
                {
                    return Err(Error::new(
                        path,
                        format!("{key}.path"),
                        format!("`{to}` is not an absolute path of a file in the image"),
                    ));
                }
                if !assembled.insert(to.as_str()) {
                    return Err(Error::new(
                        path,
                        format!("{key}.path"),
                        format!("{to} is assembled twice"),
                    ));
                }
                if file.order.is_empty() {
                    return Err(Error::new(
                        path,
                        format!("{key}.order"),
                        "no parts: name the components, and `os` for the OS's file",
                    ));
                }
                let mut named = std::collections::BTreeSet::new();
                for (n, name) in file.order.iter().enumerate() {
                    let fault = if !named.insert(name.as_str()) {
                        Some(format!("`{name}` is named twice"))
                    } else if name == "os" {
                        image
                            .os
                            .is_none()
                            .then(|| "`os` is the OS's file, and the image has no OS".to_string())
                    } else if image.initramfs.contains(name) || image.data.contains(name) {
                        Some(format!(
                            "`{name}` is not in the root filesystem; a file is assembled there only"
                        ))
                    } else if !image.components.contains(name) {
                        Some(format!("`{name}` is not one of the image's components"))
                    } else {
                        None
                    };
                    if let Some(fault) = fault {
                        return Err(Error::new(path, format!("{key}.order[{n}]"), fault));
                    }
                }
            }
            let lists = [
                ("components", &image.components),
                ("data", &image.data),
                ("initramfs", &image.initramfs),
            ];
            for (list, at, name) in lists.iter().flat_map(|(list, names)| {
                names.iter().enumerate().map(move |(at, n)| (*list, at, n))
            }) {
                if !known.contains(name) {
                    let mut message = format!("no component named `{name}` in [components]");
                    if let Some(near) = read::closest(name, &known) {
                        message.push_str(&format!("; did you mean `{near}`?"));
                    }
                    return Err(Error::new(
                        path,
                        format!("images[{index}].{list}[{at}]"),
                        message,
                    ));
                }
            }
            if let Some(budget) = &image.budget {
                let key = format!("images[{index}].budget");
                if budget.is_empty() {
                    return Err(Error::new(
                        path,
                        key,
                        "budget sets nothing: give `total`, `partitions` or `components`",
                    ));
                }
                for name in budget.partitions.keys() {
                    if name.trim().is_empty() {
                        return Err(Error::new(
                            path,
                            format!("{key}.partitions"),
                            "partition budget name must not be empty",
                        ));
                    }
                }
                for name in budget.components.keys() {
                    let fault = if name.trim().is_empty() {
                        Some("component budget name must not be empty".to_string())
                    } else if name == "os" {
                        image
                            .os
                            .is_none()
                            .then(|| "`os` is the OS's files, and the image has no OS".to_string())
                    } else if image.initramfs.contains(name) || image.data.contains(name) {
                        Some(format!(
                            "`{name}` is not in the root filesystem; a component budget counts files owned in the root"
                        ))
                    } else if !image.components.contains(name) {
                        let mut valid: Vec<String> = image.components.clone();
                        if image.os.is_some() {
                            valid.push("os".into());
                        }
                        let mut message = format!("`{name}` is not one of the image's components");
                        if let Some(near) = read::closest(name, &valid) {
                            message.push_str(&format!("; did you mean `{near}`?"));
                        }
                        Some(message)
                    } else {
                        None
                    };
                    if let Some(fault) = fault {
                        return Err(Error::new(path, format!("{key}.components.{name}"), fault));
                    }
                }
            }
        }
        if self.images.is_empty() {
            return Err(Error::new(
                path,
                "images",
                "a product has at least one image",
            ));
        }
        Ok(())
    }

    /// Reads the product file at `path` and every board and component file
    /// it names.
    pub fn load(path: impl AsRef<Path>) -> Result<Loaded, Error> {
        let product = Self::read(path)?;
        let mut boards = BTreeMap::new();
        for image in &product.images {
            if !boards.contains_key(image.board.path()) {
                let board = Board::read(image.board.path())?;
                boards.insert(image.board.path().to_path_buf(), board);
            }
        }
        let mut components = BTreeMap::new();
        for (name, file) in &product.components {
            components.insert(name.clone(), Component::read(file.path())?);
        }
        check_fragments(&product, &components)?;
        Ok(Loaded {
            product,
            boards,
            components,
        })
    }
}

/// The product file at `path`: a product that extends another is read on
/// top of it. `chain` holds the files extending it, to tell a cycle.
fn read_chain(path: &Path, chain: &mut Vec<PathBuf>) -> Result<Product, Error> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| Error::new(path, "", format!("cannot read: {error}")))?;
    let extends =
        toml::from_str::<toml::Table>(&text).is_ok_and(|table| table.contains_key("extends"));
    if extends {
        return read_extending(path, &text, chain);
    }
    let mut product: Product = read::parse(path, &text)?;
    product.file = path.to_path_buf();
    product.resolve(path.parent().unwrap_or(Path::new("")));
    crate::dockerfile::check(path, &mut product.sources)?;
    product.check()?;
    Ok(product)
}

/// A product file that extends another: what it adds. Its images' board,
/// recipe and OS are optional: an image named like one of the base's adds
/// to that one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Extending {
    #[allow(dead_code)]
    version: i64,
    name: Option<String>,
    description: Option<String>,
    extends: RelPath,
    #[serde(default)]
    sources: BTreeMap<String, Source>,
    #[serde(default)]
    components: BTreeMap<String, RelPath>,
    #[serde(default)]
    images: Vec<ImageAddition>,
}

/// An `[[images]]` entry of an extending product: see [`ImageSpec`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageAddition {
    name: String,
    board: Option<RelPath>,
    #[serde(default)]
    components: Vec<String>,
    #[serde(default)]
    data: Vec<String>,
    #[serde(default)]
    initramfs: Vec<String>,
    os: Option<OsAddition>,
    recipe: Option<String>,
    budget: Option<BudgetSpec>,
    #[serde(default)]
    keep_setid: Vec<String>,
    #[serde(default)]
    removed_accounts: Vec<RemovedAccount>,
    #[serde(default)]
    keep_runtime_libs: Vec<NamedLib>,
    base_libs: Option<BaseLibs>,
    #[serde(default)]
    prune_libs: Vec<NamedLib>,
    #[serde(default)]
    assembled: Vec<Assembled>,
    #[serde(default)]
    extra_boot_files: Vec<ExtraBootFile>,
    #[serde(default)]
    settings: toml::Table,
}

/// An image's `os` in an extending product: see [`OsSpec`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OsAddition {
    provider: Option<OsProvider>,
    source: Option<String>,
    #[serde(default)]
    fragments: Vec<RelPath>,
    #[serde(default)]
    externals: Vec<RelPath>,
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn read_extending(path: &Path, text: &str, chain: &mut Vec<PathBuf>) -> Result<Product, Error> {
    let mut file: Extending = read::parse(path, text)?;
    let dir = path.parent().unwrap_or(Path::new(""));
    let written = file.extends.path().to_path_buf();
    file.extends.resolve(dir);
    let base_path = file.extends.path().to_path_buf();
    if !base_path.is_file() {
        return Err(Error::new(
            path,
            "extends",
            format!(
                "`{}` is not a file ({}): the product this one extends is missing",
                written.display(),
                base_path.display()
            ),
        ));
    }
    chain.push(canonical(path));
    let base_canonical = canonical(&base_path);
    if let Some(at) = chain.iter().position(|file| *file == base_canonical) {
        let cycle: Vec<String> = chain[at..]
            .iter()
            .chain(std::iter::once(&base_canonical))
            .map(|file| file.display().to_string())
            .collect();
        return Err(Error::new(
            path,
            "extends",
            format!(
                "the products extend each other in a cycle: {}",
                cycle.join(" extends ")
            ),
        ));
    }
    let base = read_chain(&base_path, chain)?;
    chain.pop();
    let digest = content_digest(&base)?;
    let mut product = base;
    let base_file = product.file.clone();
    if let Some(other) = product.bases.iter().find(|b| b.name == product.name) {
        return Err(Error::new(
            path,
            "extends",
            format!(
                "{} and {} are both named `{}`; the lock names each product extended by its name",
                base_file.display(),
                other.file.display(),
                product.name
            ),
        ));
    }
    // Each name the base has comes from the base's file, unless a product
    // it extends in turn named it.
    let names: Vec<String> = product
        .sources
        .keys()
        .map(|name| format!("sources.{name}"))
        .chain(product.components.keys().map(|n| format!("components.{n}")))
        .collect();
    for name in names {
        product
            .origins
            .entry(name)
            .or_insert_with(|| base_file.clone());
    }
    product.bases.insert(
        0,
        Base {
            name: product.name.clone(),
            file: base_file.clone(),
            digest,
        },
    );
    product.file = path.to_path_buf();
    product.extends = Some(base_path);
    if let Some(name) = file.name {
        product.name = name;
    }
    if file.description.is_some() {
        product.description = file.description;
    }

    resolve_sources(&mut file.sources, dir);
    crate::dockerfile::check(path, &mut file.sources)?;
    for (name, source) in file.sources {
        add_name(&mut product.origins, path, "sources", &name)?;
        product.sources.insert(name, source);
    }
    for (name, mut component) in file.components {
        component.resolve(dir);
        add_name(&mut product.origins, path, "components", &name)?;
        product.components.insert(name, component);
    }
    for (index, mut addition) in file.images.into_iter().enumerate() {
        let key = format!("images[{index}]");
        if let Some(board) = &mut addition.board {
            board.resolve(dir);
        }
        if let Some(os) = &mut addition.os {
            for fragment in &mut os.fragments {
                fragment.resolve(dir);
            }
            for external in &mut os.externals {
                external.resolve(dir);
            }
        }
        for extra in &mut addition.extra_boot_files {
            extra.from.resolve(dir);
        }
        match product
            .images
            .iter_mut()
            .find(|image| image.name == addition.name)
        {
            Some(image) => add_to_image(image, addition, path, &key)?,
            None => product.images.push(new_image(addition, path, &key)?),
        }
    }
    product.check()?;
    Ok(product)
}

/// Records that `path` names `list.name`, unless a product it extends
/// named it already: then the error names both files.
fn add_name(
    origins: &mut BTreeMap<String, PathBuf>,
    path: &Path,
    list: &str,
    name: &str,
) -> Result<(), Error> {
    let key = format!("{list}.{name}");
    if let Some(other) = origins.get(&key) {
        return Err(Error::new(
            path,
            &key,
            format!(
                "`{name}` is in the {list} of {} too, which this product extends; give one of them another name",
                other.display()
            ),
        ));
    }
    origins.insert(key, path.to_path_buf());
    Ok(())
}

/// Adds an extending product's entry to the base's image of its name.
fn add_to_image(
    image: &mut ImageSpec,
    addition: ImageAddition,
    path: &Path,
    key: &str,
) -> Result<(), Error> {
    let os = addition.os.as_ref();
    for (field, given) in [
        ("board", addition.board.is_some()),
        ("recipe", addition.recipe.is_some()),
        ("os.provider", os.is_some_and(|os| os.provider.is_some())),
        ("os.source", os.is_some_and(|os| os.source.is_some())),
    ] {
        if given {
            return Err(Error::new(
                path,
                format!("{key}.{field}"),
                format!(
                    "the image `{}` is the extended product's: its {field} is set there, and an image of the same name here adds to it; remove {field}",
                    image.name
                ),
            ));
        }
    }
    if let Some(os) = addition.os {
        match &mut image.os {
            Some(spec) => {
                spec.fragments.extend(os.fragments);
                spec.externals.extend(os.externals);
            }
            None if !os.fragments.is_empty() => {
                return Err(Error::new(
                    path,
                    format!("{key}.os.fragments"),
                    format!(
                        "the extended product's image `{}` has no OS, so no OS fragment applies to it",
                        image.name
                    ),
                ));
            }
            None if !os.externals.is_empty() => {
                return Err(Error::new(
                    path,
                    format!("{key}.os.externals"),
                    format!(
                        "the extended product's image `{}` has no OS, so no OS external applies to it",
                        image.name
                    ),
                ));
            }
            None => {}
        }
    }
    if let Some(budget) = addition.budget {
        match &mut image.budget {
            Some(base) => base.merge(budget),
            None => image.budget = Some(budget),
        }
    }
    image.components.extend(addition.components);
    image.data.extend(addition.data);
    image.initramfs.extend(addition.initramfs);
    image.keep_setid.extend(addition.keep_setid);
    image.removed_accounts.extend(addition.removed_accounts);
    image.keep_runtime_libs.extend(addition.keep_runtime_libs);
    if addition.base_libs.is_some() {
        image.base_libs = addition.base_libs;
    }
    image.prune_libs.extend(addition.prune_libs);
    image.assembled.extend(addition.assembled);
    if !addition.extra_boot_files.is_empty() {
        check_extra_boot_files(
            path,
            &format!("{key}.extra_boot_files"),
            &addition.extra_boot_files,
            std::iter::empty(),
        )
        .or_else(|e| {
            // Source references are validated against the merged product's
            // sources in `product.check()` right after; only reject duplicate
            // destinations or bad `to` paths within this addition file here.
            if e.message.starts_with("no source named ") {
                Ok(())
            } else {
                Err(e)
            }
        })?;
        image.extra_boot_files = merge_extra_boot_files(
            std::mem::take(&mut image.extra_boot_files),
            addition.extra_boot_files,
        );
    }
    for (setting, value) in addition.settings {
        image.settings.insert(setting, value);
    }
    Ok(())
}

/// An extending product's entry that names no image of the base: a new
/// image, written whole.
fn new_image(addition: ImageAddition, path: &Path, key: &str) -> Result<ImageSpec, Error> {
    let missing = |field: &str| {
        Error::new(
            path,
            format!("{key}.{field}"),
            format!(
                "no image of the extended product is named `{}`, so this is a new image, and a new image names its {field}",
                addition.name
            ),
        )
    };
    let board = addition.board.clone().ok_or_else(|| missing("board"))?;
    let recipe = addition.recipe.clone().ok_or_else(|| missing("recipe"))?;
    let os = match addition.os {
        None => None,
        Some(os) => Some(OsSpec {
            provider: os.provider.ok_or_else(|| missing("os.provider"))?,
            source: os.source.ok_or_else(|| missing("os.source"))?,
            fragments: os.fragments,
            externals: os.externals,
        }),
    };
    Ok(ImageSpec {
        name: addition.name,
        board,
        components: addition.components,
        data: addition.data,
        initramfs: addition.initramfs,
        os,
        recipe,
        budget: addition.budget,
        keep_setid: addition.keep_setid,
        removed_accounts: addition.removed_accounts,
        keep_runtime_libs: addition.keep_runtime_libs,
        base_libs: addition.base_libs,
        prune_libs: addition.prune_libs,
        assembled: addition.assembled,
        extra_boot_files: addition.extra_boot_files,
        settings: addition.settings,
    })
}

impl Loaded {
    /// `sha256:<hex>` over what an image's Buildroot downloads are worked
    /// out from, as written: its OS table, the Buildroot source's lock
    /// want, and the bytes of its board, family and OS fragment files, each
    /// by its path relative to the product file. `None` for an image with no
    /// OS. A file the digest does not cover (a component's) can still add a
    /// download: the build checks the list Buildroot gives against the lock.
    fn downloads_digest(&self, image: &ImageSpec) -> Option<String> {
        let os = image.os.as_ref()?;
        let dir = self.product.file.parent().unwrap_or(Path::new(""));
        let mut text = String::from("gaia os downloads inputs 1\n");
        text.push_str(&format!(
            "provider {:?}\nsource {}\n",
            os.provider, os.source
        ));
        if let Some(source) = self.product.sources.get(&os.source) {
            let name = format!("{}.{}", self.product.name, os.source);
            for (name, want) in source.wants(&name) {
                text.push_str(&format!("want {name} {want:?}\n"));
            }
        }
        let mut files = vec![("board", image.board.path().to_path_buf())];
        if let Some(family) = self
            .boards
            .get(image.board.path())
            .and_then(|b| b.family.clone())
        {
            files.push(("family", family));
        }
        files.extend(
            os.fragments
                .iter()
                .map(|f| ("fragment", f.path().to_path_buf())),
        );
        for external in &os.externals {
            let mut tree = Vec::new();
            if walk_tree_files(external.path(), &mut tree).is_ok() && !tree.is_empty() {
                files.extend(tree.into_iter().map(|f| ("external", f)));
            } else {
                files.push(("external", external.path().to_path_buf()));
            }
        }
        for (what, file) in files {
            // An unreadable file was refused when it was loaded; its
            // absence here still changes the digest.
            let sum = std::fs::read(&file)
                .map(|bytes| hex(&Sha256::digest(&bytes)))
                .unwrap_or_default();
            text.push_str(&format!("{what} {}\0{sum}\n", relative(&file, dir)));
        }
        Some(format!("sha256:{}", hex(&Sha256::digest(text.as_bytes()))))
    }
}

/// Collects every file under `dir` recursively, sorted by path.
fn walk_tree_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    entries.sort();
    for entry in entries {
        let meta = std::fs::symlink_metadata(&entry)?;
        if meta.is_dir() {
            walk_tree_files(&entry, out)?;
        } else {
            out.push(entry);
        }
    }
    Ok(())
}

/// [`Base::digest`] of `base`, read whole.
fn content_digest(base: &Product) -> Result<String, Error> {
    let mut files = BTreeSet::new();
    files.insert(base.file.clone());
    files.extend(base.bases.iter().map(|b| b.file.clone()));
    files.extend(base.components.values().map(|c| c.path().to_path_buf()));
    for image in &base.images {
        files.insert(image.board.path().to_path_buf());
        let board = Board::read(image.board.path())?;
        if let Some(family) = board.family {
            files.insert(family);
        }
        if let Some(boot) = &board.boot {
            for extra in &boot.extra_files {
                if let FileRef::Local { file } = &extra.from {
                    files.insert(file.path().to_path_buf());
                }
            }
        }
        for extra in &image.extra_boot_files {
            if let FileRef::Local { file } = &extra.from {
                files.insert(file.path().to_path_buf());
            }
        }
        if let Some(os) = &image.os {
            files.extend(os.fragments.iter().map(|f| f.path().to_path_buf()));
            for external in &os.externals {
                let mut tree = Vec::new();
                walk_tree_files(external.path(), &mut tree).map_err(|error| {
                    Error::new(
                        &base.file,
                        "",
                        format!("cannot read {}: {error}", external.path().display()),
                    )
                })?;
                files.extend(tree);
            }
        }
    }
    let dir = base.file.parent().unwrap_or(Path::new(""));
    let mut lines: Vec<String> = Vec::new();
    for file in &files {
        let bytes = std::fs::read(file).map_err(|error| {
            Error::new(
                &base.file,
                "",
                format!("cannot read {}: {error}", file.display()),
            )
        })?;
        lines.push(format!(
            "{}\0{}\n",
            relative(file, dir),
            hex(&Sha256::digest(&bytes))
        ));
    }
    lines.sort();
    Ok(format!("sha256:{}", hex(&Sha256::digest(lines.concat()))))
}

/// Each fragment a component of an image gives is a part of a file the
/// image assembles, named in its order; each name in an order has one.
fn check_fragments(
    product: &Product,
    components: &BTreeMap<String, Component>,
) -> Result<(), Error> {
    for (index, image) in product.images.iter().enumerate() {
        for name in image
            .components
            .iter()
            .chain(&image.initramfs)
            .chain(&image.data)
        {
            let Some(component) = components.get(name) else {
                continue;
            };
            for (at, fragment) in component.fragments.iter().enumerate() {
                let fault = if !image.components.contains(name) {
                    Some(format!(
                        "{name} is not in the root filesystem of the image {}, and a fragment is a part of a file there",
                        image.name
                    ))
                } else {
                    match image.assembled.iter().find(|file| file.path == fragment.to) {
                        None => Some(format!(
                            "the image {} assembles no {}; its product says whose parts make it with [[images.assembled]]",
                            image.name, fragment.to
                        )),
                        Some(file) if !file.order.contains(name) => Some(format!(
                            "{name} is not in the order of {} in the image {}",
                            fragment.to, image.name
                        )),
                        Some(_) => None,
                    }
                };
                if let Some(fault) = fault {
                    return Err(Error::new(
                        &component.file,
                        format!("fragments[{at}].to"),
                        fault,
                    ));
                }
            }
        }
        for (at, file) in image.assembled.iter().enumerate() {
            for (n, name) in file.order.iter().enumerate() {
                let Some(component) = components.get(name) else {
                    continue;
                };
                if !component.fragments.iter().any(|f| f.to == file.path) {
                    return Err(Error::new(
                        &product.file,
                        format!("images[{index}].assembled[{at}].order[{n}]"),
                        format!("{name} gives no fragment of {}", file.path),
                    ));
                }
            }
        }
    }
    Ok(())
}

impl Product {
    /// What the lock must hold for the product's own sources, named
    /// `<product>.<source>`.
    pub fn wants(&self) -> Vec<(String, Want)> {
        self.sources
            .iter()
            .flat_map(|(name, source)| source.wants(&format!("{}.{name}", self.name)))
            .collect()
    }
}

impl Loaded {
    /// What the lock must hold: the product's, every board's and every
    /// component's sources, and each product it extends.
    pub fn wants(&self) -> Vec<(String, Want)> {
        let mut wants: Vec<_> = self.product.wants();
        wants.extend(self.product.bases.iter().map(|base| {
            (
                format!("extends.{}", base.name),
                Want::Product {
                    path: base.file.display().to_string(),
                    digest: base.digest.clone(),
                },
            )
        }));
        wants.extend(self.boards.values().flat_map(Board::wants));
        wants.extend(self.components.values().flat_map(Component::wants));
        wants.extend(self.product.images.iter().filter_map(|image| {
            let promise = image.base_libs.as_ref()?;
            Some((
                format!("base-libs.{}", image.name),
                Want::Promise {
                    level: promise.level.to_string(),
                    libs: gaia_lock::promise_libs(&promise.libs),
                    released: promise.released.map(|r| r.to_string()),
                },
            ))
        }));
        wants.extend(self.product.images.iter().filter_map(|image| {
            let inputs = self.downloads_digest(image)?;
            Some((
                format!("{}.os.downloads", image.name),
                Want::Downloads { inputs },
            ))
        }));
        wants.sort_by(|a, b| a.0.cmp(&b.0));
        wants.dedup_by(|a, b| a.0 == b.0);
        wants
    }
}
