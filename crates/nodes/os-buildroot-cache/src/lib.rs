//! `gaia.os.buildroot`'s caches, as nodes and the rules they follow.
//!
//! The Buildroot node (`gaia-os-buildroot`) takes a download directory and
//! config fragments. This crate fills the one from the lock and supplies the
//! other, and it explains the two things a cache can change:
//!
//! - **Downloads** (`downloads`): the download directory (`BR2_DL_DIR`) is
//!   made from the lock. Each locked file is copied from the store into the
//!   directory at `<package>/<file>`, the layout Buildroot reads, and checked
//!   against its digest. A file already there with the right digest is kept.
//!   With every file present, the build needs no network: Buildroot finds
//!   each source by its hash file and never fetches it.
//! - **ccache**: the compiler cache is on when a description says
//!   `BR2_CCACHE=y` (off by default), and its directory is the host's
//!   (`ccache_dir`, one for each store). Neither is a node here: the
//!   directory is no part of the key or of the output.
//! - **Clean builds**: a change makes a new key, and the Buildroot step
//!   builds from nothing. The step itself says why (`gaia_os_buildroot::
//!   rebuild`): the config options, the toolchain or the sources that
//!   changed, or the cache that is missing, against the last build of the
//!   same output, in its log and in the run's summary.
//! - **Interrupted make** (`interrupted`): a marker a make leaves behind
//!   when it is killed, and the package build directories it was in the
//!   middle of, which are removed so the next make builds them again from
//!   the start. Finished packages keep their stamps and are not built again.
//!
//! Nothing here is a scheduler or a retry loop. Retries are Daedalus step
//! policy; the store is the only state a node keeps.

mod downloads;
mod locked;

pub use downloads::{Filled, LockedFile, fill, locked_file, os_buildroot_downloads};
pub use gaia_os_buildroot::interrupted;
pub use gaia_os_buildroot::rebuild::{reasons, settings};
pub use locked::{check, os_buildroot_locked_downloads, parse};

use daedalus::prelude::NodeRecord;

/// The nodes, for a registry.
pub const NODES: [&NodeRecord; 2] = [
    &downloads::OS_BUILDROOT_DOWNLOADS_NODE,
    &locked::OS_BUILDROOT_LOCKED_DOWNLOADS_NODE,
];
