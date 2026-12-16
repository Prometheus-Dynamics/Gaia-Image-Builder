//! Gaia's descriptions: a board file, component files and a product file.
//!
//! Each is TOML with `version = 1` at the top. A key the format does not
//! have is an error, with the key meant when one is close. Every error
//! names the file and the key ([`Error`]), and the line when it is known.
//!
//! - **Board** ([`Board`]): what the hardware is and what it needs to boot.
//!   It may extend one family file (`extends = "../family/family.toml"`);
//!   nothing else is inherited or imported.
//! - **Component** ([`Component`]): one piece of software, how it is built
//!   and what it puts in the image.
//! - **Product** ([`Product`]): which components go on which boards, the
//!   OS each image is built on, the recipe for each image and its size
//!   budget. It may extend another product file (`extends`), which may
//!   extend another: see `docs/extends.md`.
//!
//! A path in a description is relative to the file it is written in. There
//! is no interpolation: a value is what is written.
//!
//! Sources are named per file and pinned by the lock; [`Loaded::wants`]
//! gives the lock check its list, named `<product, board or component>.<source>`.
//! A git source may name a `subdir`: a directory of its checkout to use as
//! the source's tree. The lock still pins the commit alone.

mod board;
mod common;
mod component;
mod dockerfile;
mod error;
mod product;
mod read;
mod validate;

pub use board::{
    Board, Boot, Bootloader, Disk, Firmware, Flash, KERNEL_IMAGES, KERNEL_TOOLCHAINS, Kernel,
    Medium, Overlay, PartitionNeed, PartitionSize, Scheme, TrustedFirmware, WRAP_KINDS,
};
pub use common::{
    ExtraBootFile, FileRef, ImagePlatform, Mode, RUST_DIST, RelPath, RustPiece, SizeText, Source,
    Subdir, local_git, merge_extra_boot_files, rust_host_triple, rust_pieces, rust_source_pieces,
};
pub use component::{
    BUILD_PATHS, Build, Component, Fragment, Generate, GenerateImage, GenerateTool, Group,
    InSource, Install, InstallFrom, MemberFile, MemberSpec, Package, Requires, Service, User,
};
pub use error::Error;
pub use product::{
    Assembled, Base, BaseLibs, BudgetSpec, ImageSpec, Loaded, NamedLib, OsProvider, OsSpec,
    Product, RemovedAccount,
};
pub use read::VERSION;
pub use validate::{Kind, kind_of, validate};
