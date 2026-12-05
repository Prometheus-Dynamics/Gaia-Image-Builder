# A bootloader's USB sign of life

A board with no serial cable attached gives no sign that it reached its
bootloader. With this option set in a board's or family's `[bootloader]`
table:

```toml
[bootloader]
source = "u-boot"
usb_sign_of_life = true
```

U-Boot's console also goes to a USB CDC ACM gadget on the board's USB
device port, from U-Boot's preboot command onwards. The host sees a new
serial port (`/dev/ttyACM*` on Linux, through the stock `cdc_acm` driver),
and can read the console and type on it, including to stop the autoboot.
The serial port keeps working as before. Only ACM is used: no other gadget
function, and nothing to set up on the host.

Leave it unset (or `false`) and U-Boot is built exactly as before:
`gaia plan` gives the same plan, node for node. A board's value replaces
its family's.

## What Gaia adds

Gaia carries the pieces in `crates/core/graph/u-boot-usb-sign-of-life/`:

- **Three patches to U-Boot**, applied after the board's own patches.
  Stock U-Boot cannot do this safely. Each patch's header cites the lines
  it fixes:
  - `0001`: `acm_stdio_start` waits until a host connects, so with no host
    attached the boot never goes on. The patch makes it return at once.
  - `0002`: a console write waits with no limit for a host that opened the
    port and stopped reading. The patch bounds that wait at 100 ms.
  - `0003`: nothing stops the gadget before the OS starts. The patch has
    `bootm_final` remove it.
- **A U-Boot config fragment**, after the board's fragments. It turns on
  `USB_FUNCTION_ACM` and `CONSOLE_MUX`, and sets this preboot command:
  `setenv stdin serial,usbacm; setenv stdout serial,usbacm; setenv stderr serial,usbacm`.
- `cover-letter.txt`: the text for proposing the patches upstream. Nothing
  has been sent.

The patches are written for U-Boot v2026.10
(`5508406582f6f7120dce0c4b3059819a41788db2`). `gaia plan` refuses a lock
that pins the board's U-Boot source at any other commit. A patch that
applies cleanly to another version can still be wrong for it, so when the
pin moves, someone has to check each patch's reasons against the new
source. Gaia applies the patches strictly (`patch -p1 --fuzz=0`).

## How it behaves

All of this is from the U-Boot source at the pin, with the patches applied:

- **No host attached**: the boot does not wait. Each console call polls the
  USB controller once, so a host that comes later can still enumerate the
  gadget. What is written before a host connects is kept in a 2048-byte
  buffer. Once the buffer is full, the oldest output is overwritten
  (`lib/circbuf.c` `buf_push`): a write never blocks on a full buffer.
- **A host that enumerates the gadget but never opens the port** (DTR not
  set): writes go to the buffer, and the transmit loop stops at the DTR
  check, as in stock U-Boot.
- **A host that opens the port and stops reading**: the first write after
  that waits at most 100 ms. After that the port counts as stalled, and
  each write polls once and returns, until the host reads again. A host
  that keeps taking one packet just before each 100 ms runs out can hold a
  single write for at most 500 ms: 2048 bytes in 512-byte packets.
- **When the OS starts**: `bootm_final` (`boot/bootm.c`) calls
  `dm_remove_devices_active`, which now removes the dwc3 peripheral. That
  unregisters the gadget, stops the controller and powers down its PHYs,
  so the host sees the port go away before the kernel runs, and the
  kernel's own gadget starts from a stopped controller. The EFI boot path
  (`efi_exit_boot_services`) does the same.
- **If the gadget fails to start** (no USB device controller, say): U-Boot
  drops `usbacm` from the console list and keeps the serial port.

The gadget is probed when the preboot command runs, which costs the
controller's probe time at boot. Nothing waits on a host.

## Which boards

Any U-Boot board whose USB device port is a dwc3 controller that U-Boot
drives in peripheral or OTG mode: the RK35xx family's boards, for example.
On another controller, patches 0001 and 0002 still apply, but 0003 does
not remove the gadget before the OS starts.

The ZERO 3E example board has it on (`examples/boards/zero-3e/board.toml`),
set on the board and not on the RK35xx family, so the family's other boards
are built as before. Untested on board.
