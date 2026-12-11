# An OS config's way in

**The rule: an image's Buildroot config starts from nothing.** Gaia builds it
from Buildroot's `allnoconfig`, then the toolchain defaults, the board's
fragments and the product's, in that order. Everything a defconfig turns on
by default is off until a fragment names it: a writable root, the network
scripts, root's login and a console. An image whose fragments name none of
them boots with no way in.

`gaia plan` says so, as a notice and not an error, since a flasher or an
appliance may mean to have none:

```
way-in  k230d-zero: the OS config has no network bring-up (BR2_SYSTEM_DHCP with ifupdown scripts or systemd-networkd, or dhcpcd, NetworkManager or connman). A component may give one; for a flasher, none may be meant (docs/os-config.md)
```

It checks the fragments as Buildroot applies them (a later line for a symbol
wins, and `# BR2_X is not set` unsets it) for three things:

- **A console login**: `BR2_TARGET_GENERIC_GETTY=y` with a
  `BR2_TARGET_GENERIC_GETTY_PORT`, and `BR2_TARGET_ENABLE_ROOT_LOGIN=y`.
- **Network bring-up**: `BR2_SYSTEM_DHCP` with BusyBox init's ifupdown scripts
  (`BR2_PACKAGE_IFUPDOWN_SCRIPTS`) or systemd-networkd, or dhcpcd,
  NetworkManager or connman.
- **An SSH server**: dropbear or openssh's server. With no console login and
  no SSH server there is no way in, and the notice says that too.

A component can give a way in the config cannot show (a USB gadget network
script, its own getty unit). The notice says so and does not count those.

## BusyBox init, minimal and usable

```
# A writable root, after the kernel mounts it read-only.
BR2_TARGET_GENERIC_REMOUNT_ROOTFS_RW=y
# /dev filled by mdev.
BR2_ROOTFS_DEVICE_CREATION_DYNAMIC_MDEV=y
# BusyBox itself: init, the shell, the applets. Applets its default config
# leaves out (udhcpd, say) go in a BusyBox fragment of their own:
# BR2_PACKAGE_BUSYBOX_CONFIG_FRAGMENT_FILES="@here@/busybox.fragment"
BR2_PACKAGE_BUSYBOX=y
# eth0 by DHCP, through the ifupdown scripts.
BR2_SYSTEM_DHCP="eth0"
BR2_PACKAGE_IFUPDOWN_SCRIPTS=y
# Root's login on the serial console: the port is the board's.
BR2_TARGET_ENABLE_ROOT_LOGIN=y
BR2_TARGET_GENERIC_GETTY=y
BR2_TARGET_GENERIC_GETTY_PORT="ttyS2"
BR2_TARGET_GENERIC_GETTY_BAUDRATE_KEEP=y
# SSH, once the network is up.
BR2_PACKAGE_DROPBEAR=y
```

`examples/products/zero-3e-demo/os.fragment` is this, with its toolchain
and bootloader lines.

## systemd, minimal and usable

```
# systemd as init: it needs a glibc toolchain with headers new enough for it.
BR2_INIT_SYSTEMD=y
BR2_PACKAGE_SYSTEMD=y
# /dev is systemd's own udev: Buildroot asks no /dev question under it.
BR2_TARGET_GENERIC_REMOUNT_ROOTFS_RW=y
# eth0 by DHCP: Buildroot writes a .network file for systemd-networkd.
# networkd's own default is y, which allnoconfig does not keep: name it.
BR2_SYSTEM_DHCP="eth0"
BR2_PACKAGE_SYSTEMD_NETWORKD=y
# Root's login on the serial console: systemd's serial getty on this port.
BR2_TARGET_ENABLE_ROOT_LOGIN=y
BR2_TARGET_GENERIC_GETTY=y
BR2_TARGET_GENERIC_GETTY_PORT="ttyS0"
# SSH.
BR2_PACKAGE_DROPBEAR=y
```

Each line is one Buildroot would otherwise leave off here. Check the resolved
config with `gaia build --config-only`: Gaia fails a fragment line Buildroot
did not keep, so a symbol a dependency refuses is named, not silently lost.

## Where it builds

Buildroot compiles its own host tools, with the compiler of the machine it runs
on. So that every machine makes the same ones, Gaia runs every Buildroot and
kernel module make in one pinned root filesystem: Debian, its base image pinned
by digest and its packages by date
([`root/Dockerfile`](../crates/nodes/os-buildroot/root/Dockerfile)). The step
`buildroot.root` makes it once with podman and keeps it in the store. Its digest
is in the key of every step that runs in it. The makes have no network: their
downloads come from the lock.

On a machine with no podman, `GAIA_BUILDROOT_ROOT=machine` runs the makes on the
machine itself. The versions of its compiler, linker and C library are then in
the keys instead, so such a build shares no Buildroot step with a pinned one.
