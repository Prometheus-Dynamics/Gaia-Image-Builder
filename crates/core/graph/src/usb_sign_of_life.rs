//! A bootloader's USB sign of life (`[bootloader] usb_sign_of_life`):
//! U-Boot's console on a USB CDC ACM gadget as well as the serial port, so
//! a host with no serial cable sees the board reach the bootloader.
//!
//! Gaia carries what it takes, in `u-boot-usb-sign-of-life/`: three patches
//! of U-Boot and a config fragment. Stock U-Boot cannot do this safely.
//! The patches fix it, each one's header citing the lines it fixes:
//!
//! - **0001**: `acm_stdio_start` waits for a host to connect, so the boot
//!   hangs with none attached. It now returns at once.
//! - **0002**: `__acm_tx` waits with no bound for a host that opened the
//!   port and stopped reading. It now waits at most 100 ms, once.
//! - **0003**: nothing stops the gadget before the OS starts. The dwc3
//!   peripheral is now removed by `bootm_final`'s
//!   `dm_remove_devices_active`.
//!
//! The fragment turns on the ACM function and console multiplexing, and a
//! preboot command adds `usbacm` beside `serial` for stdin, stdout and
//! stderr. `cover-letter.txt` is the upstream text for the three patches,
//! not sent.
//!
//! The patches are written for one U-Boot commit, [`UBOOT_COMMIT`], and
//! the plan refuses a lock with another. A new pin means checking each
//! patch's reasons against the new source, then changing the commit here.

use crate::Error;
use gaia_describe::Board;
use gaia_lock::{Entry, Lock};

/// The U-Boot commit the patches are written for: v2026.10.
pub(crate) const UBOOT_COMMIT: &str = "5508406582f6f7120dce0c4b3059819a41788db2";

/// The patches, in order: each file's name and its text.
pub(crate) const PATCHES: [(&str, &str); 3] = [
    (
        "0001-usb-gadget-f_acm-do-not-wait-for-a-host-in-acm_stdio.patch",
        include_str!(
            "../u-boot-usb-sign-of-life/0001-usb-gadget-f_acm-do-not-wait-for-a-host-in-acm_stdio.patch"
        ),
    ),
    (
        "0002-usb-gadget-f_acm-bound-the-wait-for-the-host-to-take.patch",
        include_str!(
            "../u-boot-usb-sign-of-life/0002-usb-gadget-f_acm-bound-the-wait-for-the-host-to-take.patch"
        ),
    ),
    (
        "0003-usb-dwc3-generic-stop-the-peripheral-before-the-OS-s.patch",
        include_str!(
            "../u-boot-usb-sign-of-life/0003-usb-dwc3-generic-stop-the-peripheral-before-the-OS-s.patch"
        ),
    ),
];

/// The U-Boot config fragment: its file name and text.
pub(crate) const FRAGMENT: (&str, &str) = (
    "usb-sign-of-life.fragment",
    include_str!("../u-boot-usb-sign-of-life/u-boot.fragment"),
);

const KEY: &str = "bootloader.usb_sign_of_life";

/// The board's U-Boot is a source locked at [`UBOOT_COMMIT`]. A source
/// not in the lock yet is left to the lock check that follows.
pub(crate) fn check(board: &Board, source: Option<&str>, lock: &Lock) -> Result<(), Error> {
    let Some(name) = source else {
        return Err(Error::at(
            &board.file,
            KEY,
            "Gaia's sign-of-life patches are applied to the bootloader's source, and it names none (`source`)",
        ));
    };
    let locked = format!("{}.{name}", board.name);
    match lock.get(&locked) {
        None => Ok(()),
        Some(Entry::Git { commit, .. }) if commit == UBOOT_COMMIT => Ok(()),
        Some(Entry::Git { commit, .. }) => Err(Error::at(
            &board.file,
            KEY,
            format!(
                "Gaia's sign-of-life patches are written for U-Boot {UBOOT_COMMIT} (v2026.10), and the lock has {locked} at {commit}: they are checked against one commit only"
            ),
        )),
        Some(_) => Err(Error::at(
            &board.file,
            KEY,
            format!(
                "Gaia's sign-of-life patches are written for U-Boot's git commit {UBOOT_COMMIT} (v2026.10), and {locked} is not a git source"
            ),
        )),
    }
}
