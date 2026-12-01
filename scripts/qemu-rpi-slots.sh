#!/usr/bin/env bash
# Boots a Raspberry Pi 5 / CM5 first-flash disk image (.img or .img.xz) in
# qemu-system-aarch64 -M virt, with no firmware: this script does the part
# of the Pi firmware a slot boot uses, then boots the kernel directly.
#
# Everything after the kernel is the image's own bytes: the initramfs and
# the command line from the boot partition, the boot partition itself, the
# root and data partitions. The kernel (--kernel: one with the drivers the
# virt machine needs) and the device tree (the virt machine's) are not, and
# each boot says which bytes those were (boot-N.replaced in the state
# directory, with their SHA-256).
#
#   scripts/qemu-rpi-slots.sh image-...-qemu.img.xz
#   scripts/qemu-rpi-slots.sh --kernel Image --print board.img.xz
#   scripts/qemu-rpi-slots.sh --profile board --kernel Image <dir with config.txt and boot.img>
#
# What it emulates, per boot, from the image's first FAT partition:
# - config.txt (tryboot.txt on a tryboot), its `include` lines and the
#   [all], [cm5], [pi5], [tryboot], [boot_count&N], [boot_count>N],
#   [boot_count<N] and [boot_count=N] sections; other sections are skipped.
#   In the default profile the boot count those sections test stays at
#   --boot-count (0) on every boot and none is given to the OS; the board
#   profile counts boots as the firmware does (see below);
# - os_prefix, kernel= (default kernel_2712.img, else kernel8.img),
#   cmdline= (default cmdline.txt) and `initramfs <file> [followkernel]`;
#   device_tree= and dtoverlay= are not applied (the device tree is virt's),
#   except the board overlay's marker (below).
#   A file in a fixed-size bay is padded with zeros: the command line is
#   read up to its padding; the kernel takes an initramfs's zeros as it is;
# - console=serial0 becomes ttyAMA0, the virt machine's PL011, and other
#   console= arguments are dropped so the serial console is /dev/console;
#   nothing else is changed or added (--append adds), and each boot records
#   whether the line it booted is the image's;
# - /chosen/bootloader/tryboot in the device tree, 1 on a tryboot and 0
#   otherwise, and /chosen/bootloader/boot-mode (--boot-mode, 1: the SD or
#   eMMC), as the firmware sets them;
# - the boot source: the disk is a virtio-mmio device, and its device tree
#   node is moved to the path the command line names for this boot mode
#   (the word `<prefix>.src.rpi-boot-mode-<N>=<path>`), so a program that
#   finds its disk by that path, through the disk's of_node in sysfs, finds
#   this one. The command line itself is passed as it is. The moved node is
#   checked in the built device tree: there, a virtio-mmio node with the
#   disk's transport, or the boot fails with words;
# - /serial-number in the device tree (--serial, default 1000000052540077),
#   as a Pi's firmware sets it, so the board keeps one identity across runs;
# - the board overlay's marker: for each dtoverlay= the boot's config names
#   (<os_prefix><overlay_prefix, default overlays/><name>.dtbo), the
#   fragment that targets / and carries lemnos { lemnos,board;
#   lemnos,overlay-sha256 } gives those two properties to /lemnos in the
#   virt tree, as the firmware's applying the overlay would. Only that
#   fragment: the overlay's other fragments are for Pi hardware. With no
#   dtoverlay=, a file missing from the boot partition (the firmware drops
#   it without a word) or no marker fragment, nothing is added, so a
#   missing overlay is refused as on the board. Each boot records whether
#   the marker was emulated and from which file.
# Other dtoverlay= fragments and dtparam= are not applied: the device tree
# is the virt machine's, so Pi hardware (RP1, CSI, PIO, the fan) is absent.
#
# Restarts: QEMU runs with -no-reboot (the board profile: paused at the
# restart instead, see the firmware mailbox below) and the serial console
# goes to a log.
# When the kernel logs "Restarting system with command '...tryboot...'"
# (`reboot "0 tryboot"`), the next boot is a tryboot; any other restart or a
# panic restart boots config.txt again, which is what the firmware does (a
# panic forgets a pending tryboot). A watchdog that fires is a restart too,
# as on the board: QEMU's WATCHDOG event (read from a second QMP socket,
# <state>/qmp-events.sock, which QEMU waits on before it starts, and
# logged in <state>/boot-N.events) ends the boot, and the next boots
# config.txt. "Power down", or QEMU quitting without a restart in the log
# or a watchdog event, ends the loop.
#
# Network (--net):
# - tap: the host's tap qtap0 (a NetworkManager "shared" connection at
#   10.77.0.1/24 gives the guest DHCP), so the guest is on a board network;
# - netns: no root needed. A user and network namespace holds its own qtap0
#   at 10.77.0.1/24 and a dnsmasq handing the guest 10.77.0.50. Run tools
#   against the guest inside it, as printed at start:
#     nsenter -t "$(cat <state>/netns.pid)" -U -n CMD
#   (as the namespace's root, which is the caller on the host, so ssh's
#   ownership checks on ~/.ssh pass)
#   The guest has no route out of the namespace;
# - user: QEMU's user-mode network with --hostfwd forwards (default host
#   15800, 15899, 19200 and 2222 to the guest's 5800, 5899, 9200 and 22);
# - auto (default): tap when qtap0 exists, else netns.
# The guest's MAC is fixed (--mac, default 52:54:00:77:00:02), so its lease
# and name stay the same across boots. An i6300esb watchdog is attached for
# kernels that carry its driver, unless --no-watchdog leaves it out (each
# boot records which). Each boot also records "seccomp: on", "off" or
# "unknown", from the configuration the kernel embeds (CONFIG_IKCONFIG;
# unknown without it): systemd's SystemCallFilter= needs it on.
#
# Board profile (--profile board): the parts of a slot-booted arm64 SBC that the
# virt machine above leaves out, each from the board's own facts:
# - the disk is an eMMC (QEMU's emmc on sdhci-pci), as the CM5's is: the
#   kernel makes mmcblk0 and the hardware areas mmcblk0boot0, mmcblk0boot1
#   (4 MiB each, read-only) and mmcblk0rpmb (4 MiB, a character device),
#   all under one controller. The image is the user area. QEMU needs that
#   area's size to be a power of two, so it is the smallest one that holds
#   the image (--disk-size gives a larger one), not the board's; the extra
#   is past the image's partitions. The controller is on PCI, so the PCI
#   host's node moves to the boot source's path (as the virtio disk's does
#   in the default profile) and the eMMC sits under it;
# - /chosen/bootloader also has, as the board's firmware sets them:
#   count, the boot's number since power-on (1 on the run's first boot,
#   counting every restart; --boot-count N starts it at N + 1), which the
#   [boot_count...] sections test too; rsts, 0x1000 on the first boot (a
#   power-on) and 0x20 after a restart; and partition, the number of the
#   FAT partition booted. These match the values measured on CM5 hardware;
# - the firmware's watchdog: when the boot's config.txt sets
#   kernel_watchdog_timeout, the firmware arms the SoC's watchdog before the
#   kernel starts, and the kernel finds it running. Here a node compatible
#   "gaia,firmware-watchdog" (timeout-sec from that setting) is put at the
#   path the image's own device tree has its power-management block at
#   (compatible brcm,bcm2712-pm or brcm,bcm2835-pm, whose watchdog cell the
#   firmware arms), with that block's address as the CPU sees it, so the
#   kernel names its device as the board's (107d200000.watchdog on a CM5).
#   The virt kernel's patched i6300esb (scripts/qemu-virt-kernel) registers
#   the watchdog on a "bcm2835-wdt" child of that device with no device
#   tree node of its own, as the BCM2712's MFD cell is, and starts it at
#   probe, marked as running. It has the board driver's (bcm2835_wdt's)
#   identity, "Broadcom BCM2835 Watchdog timer", and its hardware counts
#   at most that driver's 15999 ms, with no maximum timeout: the watchdog
#   core feeds it for a longer one (gaia,identity and
#   gaia,max-hw-heartbeat-ms). The device trees read are the boot's
#   device_tree= or else every .dtb in its os_prefix directory, which must
#   agree. Without kernel_watchdog_timeout there is no node, and the
#   i6300esb is the plain one, stopped until opened. --watchdog-scale P
#   makes that watchdog's hardware count P percent of each second asked
#   (gaia,time-scale-percent; the timeouts userspace sets and reads stay as
#   asked), for a guest that runs slower than the board under TCG: P is
#   the guest's time over the board's for the same stretch of the boot,
#   measured, and each boot records it as not like the board;
# - the USB device controller: where the image's own device tree has the
#   SoC's dwc2 (compatible brcm,bcm2835-usb or snps,dwc2) and the base tree
#   or one of the boot's dtoverlay= files enables it, not as a host only
#   (status "okay", dr_mode other than "host"), a node compatible
#   "gaia,virtual-udc" is put at that path with its CPU address, so the
#   virt kernel's usbip-vudc (scripts/qemu-virt-kernel) is the UDC with the
#   board's name (1000480000.usb on a CM5) in /sys/class/udc. It offers 7
#   endpoints per direction, numbered and listed as the board's dwc2 does
#   ("EPs: 8": ep0 and ep1in, ep1out ... ep7in, ep7out), so a gadget's
#   functions get the endpoint addresses they get on the board. With
#   --usb-host DIR, a stock host (scripts/qemu-stock-host.sh) is plugged
#   in: a second guest, x86_64 under KVM, whose vhci_hcd the UDC links to
#   over virtio vsock (relayed by socat on the host), and whose serial log
#   (<state>/boot-N.usb-host.log) is the host's view of the device. When
#   the stock host powers off, the board guest is quit and the run ends;
# The default profile (--profile virt) is unchanged: a virtio disk, and no
# count, rsts or partition in the device tree.
#
# A RAM boot (the board profile, with a directory as the image): what the
# board's EEPROM does when it boots over USB (rpiboot) or the network. The
# directory holds the config.txt it asks for first, which must say
# boot_ramdisk=1 (comments and blank lines aside, nothing else is read of
# it), and boot.img, the FAT image it then boots as it would a boot
# partition: config.txt, tryboot.txt, the kernel, initramfs, command line,
# device trees and overlays all come from boot.img, as above. Differences:
# - the boot mode is 3 (USB device boot) unless --boot-mode says;
# - the eMMC is there, blank (a sparse 32 GiB user area, or --disk-size),
#   for an image that writes it, and no boot reads it; --emmc-at PATH puts
#   its controller (the PCI host's node) at the image's path for it (on a
#   CM5: /soc@107c000000/mmc@fff000), as the boot source's path does on a
#   disk boot;
# - /chosen/bootloader has no partition: nothing was booted from one;
# - boot.img is copied into the state directory and only read.
# The firmware watchdog, the UDC and --usb-host are as for a disk. A restart
# (reboot, tryboot or the watchdog) boots the eMMC, as the firmware does
# once the USB boot is no longer asked for: the same eMMC image as a disk,
# boot mode 1, its boot partition's config.txt (or tryboot.txt), the next
# count and rsts, all recorded as later boots of the one run. An eMMC with
# no FAT boot partition by then ends the run: the firmware would go on to
# its next boot mode. A boot that gave the firmware's one-shot RPIBOOT order
# through the mailbox stand-in restarts into the RAM boot again instead.
# Not like the board after the flash: the eMMC is QEMU's, on PCI, at the
# host file's speed and a power-of-two size; the gadget is served by
# usbip-vudc over USB/IP, at high speed, not by the dwc2.
#
# The firmware mailbox (board profile; docs/board-qemu.md): the virt kernel's
# stand-in (scripts/qemu-virt-kernel/0004) is /dev/vcio, root:root 0600, for
# a "gaia,firmware-mailbox" node the runner adds. It takes the reboot order
# (0x0003808b; 3 is RPIBOOT) and the boot count set (0x0003808d) and answers
# the count get (0x0003008d). Its record is the last page of guest RAM,
# reserved: QEMU pauses at the guest's restart (-action
# reboot=shutdown,shutdown=pause), the events listener saves the page
# (<state>/boot-N.mailbox) and quits QEMU, and the runner reads it. That is
# the runner's mechanism, nothing on the board. With RPIBOOT taken the next
# boot is the RAM-boot set again (once: the boot after goes to the eMMC); a
# disk run has none to serve and stops. The boot count is MODELLED from
# Lemnos's notes, not from the board: 8 bits, one higher at each boot, and a
# set's value is what the next boot adds one to.
#
# The image is never written: its contents are copied (sparse) to
# <state>/disk.img once, and the guest writes that copy. --fresh copies again.
# Nothing is added to the copy unless asked: --ssh-key FILE puts FILE at
# board/authorized_keys on its boot partition, for an OS that reads it there
# (and the boot partition is then not the image's).
#
# Options:
#   --state DIR     work directory (default: ./qemu-<image name>)
#   --profile P     virt (default) or board (see above)
#   --fresh         start again from the image
#   --kernel FILE   boot this kernel instead of the image's (the board's
#                   kernel with the virt machine's drivers, for a board image)
#   --disk-size N   grow the disk copy to N (truncate syntax, e.g. 16G); with
#                   --profile board the eMMC's user area, a power of two
#   --net MODE      auto, tap, netns or user (see above)
#   --mac MAC       the guest NIC's MAC
#   --serial HEX    the board serial number in the device tree
#   --ssh-key FILE  a public key for board/authorized_keys (default: none)
#   --boot-count N  the boot count the config sections test (default 0);
#                   with --profile board, the count before the first boot
#   --boot-mode N   the firmware's boot mode (default 1; 3 for a RAM boot)
#   --emmc-at PATH  with --profile board: the eMMC controller's device-tree
#                   path when the boot names none (a RAM boot)
#   --watchdog-scale P  with --profile board: the firmware watchdog's
#                   hardware counts P percent of each second (100-10000,
#                   default 100; see above)
#   --usb-host DIR  with --profile board: plug the stock host built in DIR
#                   by scripts/qemu-stock-host.sh into the UDC (see above;
#                   needs socat and qemu-system-x86_64, $QEMU_X86 names
#                   another)
#   --usb-host-wait S  how long the stock host waits for the gadget to link,
#                   and then for its network (default 600 s each)
#   --usb-host-connect PORT  the stock host also connects to TCP PORT on
#                   the lease's server, as a host's program would
#   --usb-host-forward H:P  the PC's 127.0.0.1:H reaches TCP P on the lease's
#                   server, through the stock host (which then stays up
#                   until each boot ends, and is plugged in again for the
#                   next): for a real client on the PC
#   --hostfwd H:G   with --net user: forward host TCP port H to guest port
#                   G (repeatable; replaces the defaults)
#   --append ARGS   add ARGS to every boot's kernel command line
#   --trial-append ARGS   add ARGS to tryboot boots' kernel command line
#                   only, to fail a trial on purpose and see it roll back
#   --trial-at N    with --trial-append: add them to the Nth tryboot of
#                   this run only (1 is the first; repeatable). Without it,
#                   every tryboot, an install's own trial among them
#   --tryboot       make the first boot a tryboot
#   --max-boots N   stop after N boots (default: no limit)
#   --no-watchdog   attach no i6300esb watchdog: a guest that feeds none
#                   is then not reset by it
#   --cpu --smp --mem   guest CPU (cortex-a76), CPUs (4), memory (4G)
#   --print         print what the first boot would use and the QEMU
#                   command, then exit (needs no QEMU)
#   --dtb           build and check the first boot's device tree, print
#                   the board overlay marker's line and the tree's path,
#                   then exit (needs QEMU, boots nothing)
#   -- ARGS         passed to QEMU
#
# A QMP socket is at <state>/qmp.sock (e.g. system_powerdown). Without a
# terminal on stdin, the serial console is the socket <state>/console.sock
# (e.g. socat - UNIX-CONNECT:<state>/console.sock), still logged. Needs mtools,
# sfdisk, xz for .xz images, dtc's fdtput, and qemu-system-aarch64 ($QEMU
# names another), dtc and python3 to move the disk's node; --net netns also
# needs unshare, ip and dnsmasq.
set -euo pipefail

usage() { sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "$0"; }

args_given=("$@")
in_netns=0
profile=virt
watchdog_scale=100
usb_host=""
# The board's dwc2 general-purpose endpoints per direction (measured on CM5
# hardware: "dwc2 1000480000.usb: EPs: 8", ep0 among them).
udc_eps=7
# The CM5's eMMC hardware areas (measured on CM5 hardware: mmcblk0boot0 and
# mmcblk0boot1 4 MiB block devices, mmcblk0rpmb 4 MiB).
emmc_boot=$((4 << 20))
emmc_rpmb=$((4 << 20))
state=""
fresh=0
kernel_override=""
disk_size=""
hostfwds=()
net=auto
append=""
trial_append=""
trial_at=()
mac=52:54:00:77:00:02
serial=1000000052540077
ssh_key=""
boot_count=0
boot_mode=""
emmc_at=""
usb_host_wait=600
usb_host_connect=""
usb_host_forward=""
tryboot=0
max_boots=0
watchdog=1
cpu=cortex-a76
smp=4
mem=4G
print_only=0
dtb_only=0
qemu_extra=()
image=""

while [[ $# -gt 0 ]]; do
	case "$1" in
	--state) state="$2"; shift 2 ;;
	--profile) profile="$2"; shift 2 ;;
	--watchdog-scale) watchdog_scale="$2"; shift 2 ;;
	--usb-host) usb_host="$2"; shift 2 ;;
	--fresh) fresh=1; shift ;;
	--kernel) kernel_override="$2"; shift 2 ;;
	--disk-size) disk_size="$2"; shift 2 ;;
	--hostfwd) hostfwds+=("$2"); shift 2 ;;
	--net) net="$2"; shift 2 ;;
	--append) append+="${append:+ }$2"; shift 2 ;;
	--trial-append) trial_append+="${trial_append:+ }$2"; shift 2 ;;
	--trial-at) trial_at+=("$2"); shift 2 ;;
	--mac) mac="$2"; shift 2 ;;
	--serial) serial="$2"; shift 2 ;;
	--ssh-key) ssh_key="$2"; shift 2 ;;
	--boot-count) boot_count="$2"; shift 2 ;;
	--boot-mode) boot_mode="$2"; shift 2 ;;
	--emmc-at) emmc_at="$2"; shift 2 ;;
	--usb-host-wait) usb_host_wait="$2"; shift 2 ;;
	--usb-host-connect) usb_host_connect="$2"; shift 2 ;;
	--usb-host-forward) usb_host_forward="$2"; shift 2 ;;
	--tryboot) tryboot=1; shift ;;
	--max-boots) max_boots="$2"; shift 2 ;;
	--no-watchdog) watchdog=0; shift ;;
	--cpu) cpu="$2"; shift 2 ;;
	--smp) smp="$2"; shift 2 ;;
	--mem) mem="$2"; shift 2 ;;
	--print) print_only=1; shift ;;
	--dtb) dtb_only=1; shift ;;
	--in-netns) in_netns=1; shift ;;
	-h | --help) usage; exit 0 ;;
	--) shift; qemu_extra=("$@"); break ;;
	-*) echo "unknown option $1 (see --help)" >&2; exit 2 ;;
	*)
		[[ -z $image ]] || { echo "one image only" >&2; exit 2; }
		image="$1"
		shift
		;;
	esac
done
[[ -n $image ]] || { usage >&2; exit 2; }
[[ -r $image ]] || { echo "cannot read $image" >&2; exit 2; }
# A directory: a RAM boot (see above).
ramdisk=0
if [[ -d $image ]]; then
	ramdisk=1
	image=$(cd "$image" && pwd)
	[[ $profile == board ]] || { echo "$image is a directory: a RAM boot, which needs --profile board" >&2; exit 2; }
	[[ -r $image/config.txt && -r $image/boot.img ]] ||
		{ echo "$image: a RAM boot's directory holds config.txt and boot.img" >&2; exit 2; }
	sed 's/#.*//;s/^[[:space:]]*//;s/[[:space:]]*$//' "$image/config.txt" | grep -qx 'boot_ramdisk=1' ||
		{ echo "$image/config.txt does not say boot_ramdisk=1: the firmware would not boot boot.img" >&2; exit 2; }
	[[ -z $ssh_key || $ssh_key == none ]] || { echo "--ssh-key writes a boot partition; a RAM boot's boot.img is only read" >&2; exit 2; }
	[[ -n $boot_mode ]] || boot_mode=3
fi
[[ -n $boot_mode ]] || boot_mode=1
[[ $usb_host_wait =~ ^[0-9]+$ ]] || { echo "--usb-host-wait is a number of seconds" >&2; exit 2; }
[[ -z $usb_host_connect || $usb_host_connect =~ ^[0-9]+$ ]] || { echo "--usb-host-connect is a TCP port" >&2; exit 2; }
[[ -z $usb_host_forward || $usb_host_forward =~ ^[0-9]+:[0-9]+$ ]] || { echo "--usb-host-forward is HOST-PORT:BOARD-PORT" >&2; exit 2; }
[[ -z $emmc_at || $profile == board ]] || { echo "--emmc-at needs --profile board" >&2; exit 2; }
[[ -z $emmc_at || $emmc_at == /* ]] || { echo "--emmc-at is a device-tree path, /..." >&2; exit 2; }
[[ ${#hostfwds[@]} -gt 0 ]] || hostfwds=(15800:5800 15899:5899 19200:9200 2222:22)
if [[ $net == auto ]]; then
	net=netns
	[[ ! -e /sys/class/net/qtap0 ]] || net=tap
fi
case "$net" in
tap | netns | user) ;;
*) echo "--net is auto, tap, netns or user, not $net" >&2; exit 2 ;;
esac

for tool in mtype mcopy mmd sfdisk fdtput fdtget dtc python3; do
	command -v "$tool" > /dev/null || { echo "missing $tool (mtools, util-linux, dtc, python3)" >&2; exit 2; }
done
[[ $boot_count =~ ^[0-9]+$ && $boot_count -lt 256 ]] || { echo "--boot-count is 0 to 255" >&2; exit 2; }
for n in "${trial_at[@]}"; do
	[[ $n =~ ^[1-9][0-9]*$ ]] || { echo "--trial-at $n: a tryboot's number, 1 or more" >&2; exit 2; }
done
[[ ${#trial_at[@]} -eq 0 || -n $trial_append ]] || { echo "--trial-at needs --trial-append" >&2; exit 2; }
[[ $boot_mode =~ ^[0-9]+$ ]] || { echo "--boot-mode is a number" >&2; exit 2; }
[[ $watchdog_scale =~ ^[0-9]+$ && $watchdog_scale -ge 100 && $watchdog_scale -le 10000 ]] ||
	{ echo "--watchdog-scale is a percentage from 100 to 10000, not $watchdog_scale" >&2; exit 2; }
case "$profile" in
virt | board) ;;
*) echo "--profile is virt or board, not $profile" >&2; exit 2 ;;
esac
qemu_x86=${QEMU_X86:-qemu-system-x86_64}
[[ -n $usb_host || ( $usb_host_wait == 600 && -z $usb_host_connect && -z $usb_host_forward ) ]] ||
	{ echo "--usb-host-wait, --usb-host-connect and --usb-host-forward need --usb-host" >&2; exit 2; }
if [[ -n $usb_host ]]; then
	[[ $profile == board ]] || { echo "--usb-host needs --profile board" >&2; exit 2; }
	[[ -r $usb_host/kernel && -r $usb_host/initramfs.cpio.gz ]] ||
		{ echo "--usb-host $usb_host: no kernel and initramfs.cpio.gz there (scripts/qemu-stock-host.sh makes them)" >&2; exit 2; }
	usb_host=$(cd "$usb_host" && pwd)
	if [[ $print_only -eq 0 && $dtb_only -eq 0 ]]; then
		for tool in socat "$qemu_x86"; do
			command -v "$tool" > /dev/null || { echo "missing $tool for --usb-host" >&2; exit 2; }
		done
	fi
	# Its busybox, before anything boots (once, not again in the netns): one
	# without an applet the init runs ends the stock host in a kernel panic,
	# far into the run.
	if [[ $print_only -eq 0 && $dtb_only -eq 0 && $in_netns -eq 0 ]]; then
		for tool in gzip cpio; do
			command -v "$tool" > /dev/null || { echo "missing $tool for --usb-host" >&2; exit 2; }
		done
		usb_busybox=$(mktemp -d "${TMPDIR:-/tmp}/stock-busybox.XXXXXX")
		gzip -dc "$usb_host/initramfs.cpio.gz" | (cd "$usb_busybox" && cpio --quiet -i -d ./bin/busybox bin/busybox 2> /dev/null) || true
		found=$(find "$usb_busybox" -type f -name busybox | head -n1)
		if [[ -z $found ]]; then
			rm -rf "$usb_busybox"
			echo "--usb-host $usb_host: its initramfs.cpio.gz has no bin/busybox (scripts/qemu-stock-host.sh puts one there)" >&2
			exit 2
		fi
		chmod 755 "$found"
		if ! "$(cd "$(dirname "$0")" && pwd)/qemu-stock-host/check-busybox.sh" "$found" "in $usb_host/initramfs.cpio.gz"; then
			rm -rf "$usb_busybox"
			echo "--usb-host $usb_host: build the stock host again with scripts/qemu-stock-host.sh" >&2
			exit 2
		fi
		rm -rf "$usb_busybox"
	fi
	# vsock addresses are the host's, shared by every guest on it: CIDs and
	# relay ports for this run, apart from others'.
	usb_cid_device=$((100000 + RANDOM * 4))
	usb_cid_host=$((usb_cid_device + 1))
	usb_port_device=$((40000 + (RANDOM % 10000) * 2))
	usb_port_host=$((usb_port_device + 1))
	# The stock host's init reads its options from here (scripts/qemu-stock-host/init).
	# The forward's vsock port is the stock host's own (its CID's).
	usb_forward_vport=20000
	usb_host_cmdline="console=ttyS0 loglevel=7 panic=-1 gaia.vsock-port=$usb_port_host gaia.wait=$usb_host_wait${usb_host_connect:+ gaia.connect-port=$usb_host_connect}${usb_host_forward:+ gaia.forward=$usb_forward_vport:${usb_host_forward#*:}}"
	if [[ -n $usb_host_forward ]]; then
		usb_host_forward_note="forwards the PC's 127.0.0.1:${usb_host_forward%%:*} to TCP ${usb_host_forward#*:} on the lease server (vsock port $usb_forward_vport), and stays up until the boot ends"
	fi
fi
# Where the image starts in the disk file: after the eMMC's two boot areas
# and its RPMB area, the order QEMU's emmc keeps them in its backing file.
user_off=0
[[ $profile == virt ]] || user_off=$((2 * emmc_boot + emmc_rpmb))
qemu=${QEMU:-qemu-system-aarch64}
if [[ $print_only -eq 0 ]]; then
	command -v "$qemu" > /dev/null || { echo "missing $qemu (Fedora: qemu-system-aarch64-core)" >&2; exit 2; }
fi

name=$(basename "$image")
name=${name%.xz}
name=${name%.img}
state=${state:-./qemu-$name}
mkdir -p "$state"
state=$(cd "$state" && pwd)
disk="$state/disk.img"

# --net netns: run the rest of this script as root of a new user and network
# namespace (its files stay the caller's), with qtap0 and dnsmasq in it.
if [[ $net == netns && $print_only -eq 0 && $dtb_only -eq 0 ]]; then
	if [[ $in_netns -eq 0 ]]; then
		for tool in unshare ip dnsmasq; do
			command -v "$tool" > /dev/null || { echo "missing $tool (--net netns)" >&2; exit 2; }
		done
		for file in /etc/subuid /etc/subgid; do
			grep -q "^$(id -un):" "$file" || { echo "--net netns needs a range for $(id -un) in $file" >&2; exit 2; }
		done
		# --map-auto (the caller's /etc/subuid and /etc/subgid ranges, through
		# newuidmap) allows setgroups, which dnsmasq always calls.
		exec unshare --map-root-user --map-auto -n --kill-child -- "$0" --in-netns "${args_given[@]}"
	fi
	ip link set lo up
	ip tuntap add qtap0 mode tap
	ip addr add 10.77.0.1/24 dev qtap0
	ip link set qtap0 up
	# No lease or pid file: SELinux confines dnsmasq to its own directories,
	# and the guest's address is fixed by its MAC. It runs in the foreground
	# as this script's child, so it ends with the script.
	dnsmasq --conf-file=/dev/null --keep-in-foreground --log-facility=- \
		--interface=qtap0 --bind-interfaces --port=0 --no-resolv --user=root --group=root \
		--dhcp-range=10.77.0.50,10.77.0.99,12h --dhcp-host="$mac,10.77.0.50" \
		--leasefile-ro --pid-file &
	dnsmasq_pid=$!
	trap 'kill "$dnsmasq_pid" 2> /dev/null || true' EXIT
	echo $$ > "$state/netns.pid"
	echo "== guest network: 10.77.0.50 (host side 10.77.0.1) in a namespace; reach it with" >&2
	echo "   nsenter -t \$(cat $state/netns.pid) -U -n <command>" >&2
	echo "   (ssh there needs -F /dev/null: the host's root-owned ssh_config.d is unmapped," >&2
	echo "   e.g. nsenter -t \$(cat $state/netns.pid) -U -n ssh -F /dev/null root@10.77.0.50)" >&2
fi

new_copy=0
# A copy is laid out for its profile (the image at 0, or after the eMMC's
# hardware areas): one made for the other is not booted.
disk_kind=$profile
[[ $ramdisk -eq 0 ]] || disk_kind=board-ramdisk
# What a copy was made for, as said.
made_for() {
	case $1 in
	board-ramdisk) echo "a RAM boot (--profile board)" ;;
	*) echo "--profile $1" ;;
	esac
}
if [[ $fresh -eq 0 && -e $disk && $(cat "$state/disk.profile" 2> /dev/null || echo virt) != "$disk_kind" ]]; then
	echo "$disk was made for $(made_for "$(cat "$state/disk.profile" 2> /dev/null || echo virt)"): add --fresh to make it again for $(made_for "$disk_kind")" >&2
	exit 2
fi
if [[ $fresh -eq 1 || ! -e $disk ]]; then
	new_copy=1
	rm -f "$disk" "$state/tryboot-next" "$state/disk.profile"
	if [[ $ramdisk -eq 1 ]]; then
		# A blank eMMC: its hardware areas and user area, all zeros (sparse).
		truncate -s "$user_off" "$disk"
	elif [[ $user_off -eq 0 ]]; then
		case "$image" in
		*.xz) xz -dc "$image" | cp --sparse=always /dev/stdin "$disk" ;;
		*) cp --sparse=always "$image" "$disk" ;;
		esac
	else
		# The hardware areas first (empty), then the image as the user area.
		truncate -s "$user_off" "$disk"
		case "$image" in
		*.xz) xz -dc "$image" ;;
		*) cat "$image" ;;
		esac | dd of="$disk" bs=1M seek=$((user_off >> 20)) conv=sparse,notrunc status=none
	fi
	echo "$disk_kind" > "$state/disk.profile"
fi
if [[ $user_off -eq 0 ]]; then
	[[ -z $disk_size ]] || truncate -s ">$disk_size" "$disk"
else
	# The eMMC's user area: a power of two (QEMU's rule), at least the image.
	have=$(($(stat -c %s "$disk") - user_off))
	if [[ -n $disk_size ]]; then
		want=$(numfmt --from=iec "${disk_size%B}")
		[[ $((want & (want - 1))) -eq 0 ]] || { echo "--disk-size $disk_size: an eMMC's user area is a power of two (QEMU)" >&2; exit 2; }
		[[ $want -ge $have ]] || { echo "--disk-size $disk_size is smaller than the image ($have bytes)" >&2; exit 2; }
	elif [[ $ramdisk -eq 1 ]]; then
		# The CM5's 32 GB eMMC fits in 32 GiB, the power of two above it.
		want=$((32 << 30))
	else
		want=1
		while [[ $want -lt $have ]]; do want=$((want * 2)); done
	fi
	truncate -s $((user_off + want)) "$disk"
	emmc_user=$want
fi
[[ $tryboot -eq 0 ]] || : > "$state/tryboot-next"

# The byte offset in the disk file of the first FAT partition (MBR types b,
# c, e), as the firmware boots from it, and its number: "<offset> <n>".
fat_offset() {
	local table=$disk
	if [[ $user_off -ne 0 ]]; then
		table="$state/user-head.img"
		dd if="$disk" of="$table" bs=1M skip=$((user_off >> 20)) count=1 status=none
	fi
	sfdisk -d "$table" 2> /dev/null | awk -F'[=,]' -v off="$user_off" '
		/^\// { n++ }
		/^\// && $0 ~ /type= *(b|c|e)([^0-9a-f]|$)/ {
			for (i = 1; i <= NF; i++) if ($i ~ /start/) { gsub(/ /, "", $(i + 1)); print off + $(i + 1) * 512, n; exit }
		}'
}

fat_has() { mtype -i "$fat" "::$1" > /dev/null 2>&1; }

# Prints key=value lines the firmware would act on from config file $1,
# following includes and sections. $2 is 1 on a tryboot. An include is
# textual: a section it opens goes on after it, so cfg_on is global.
cfg_on=1
read_config() {
	local file=$1 line key value
	fat_has "$file" || { echo "the boot partition has no $file" >&2; return 1; }
	while IFS= read -r line || [[ -n $line ]]; do
		line=${line%%#*}
		line=${line%$'\r'}
		line=$(printf '%s' "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
		[[ -n $line ]] || continue
		if [[ $line == \[*\] ]]; then
			case "$line" in
			"[all]" | "[cm5]" | "[pi5]") cfg_on=1 ;;
			"[tryboot]") cfg_on=$2 ;;
			"[boot_count&"*"]")
				local mask=${line#\[boot_count&}
				mask=${mask%\]}
				cfg_on=0
				[[ $mask =~ ^[0-9]+$ && $((count & mask)) -ne 0 ]] && cfg_on=1
				;;
			"[boot_count>"*"]" | "[boot_count<"*"]" | "[boot_count="*"]")
				local op=${line:11:1} n=${line:12}
				n=${n%\]}
				cfg_on=0
				if [[ $n =~ ^[0-9]+$ ]]; then
					case "$op" in
					">") [[ $count -gt $n ]] && cfg_on=1 ;;
					"<") [[ $count -lt $n ]] && cfg_on=1 ;;
					"=") [[ $count -eq $n ]] && cfg_on=1 ;;
					esac
				fi
				;;
			*) cfg_on=0 ;;
			esac
			continue
		fi
		[[ $cfg_on -eq 1 ]] || continue
		case "$line" in
		include\ *) read_config "${line#include }" "$2" ;;
		initramfs\ *) echo "initramfs=${line#initramfs }" ;;
		*=*)
			key=${line%%=*}
			value=${line#*=}
			echo "$key=$value"
			;;
		esac
	done < <(mtype -i "$fat" "::$file")
}

# Sets boot_kernel, boot_initramfs, boot_cmdline from the FAT for tryboot $1.
plan_boot() {
	local config=config.txt settings key value prefix="" kernel="" cmdline=cmdline.txt initramfs="" arg out
	local overlay_prefix=overlays/ name overlays=() device_tree=""
	boot_watchdog=""
	[[ $1 -eq 0 ]] || config=tryboot.txt
	cfg_on=1
	settings=$(read_config "$config" "$1")
	while IFS= read -r line; do
		[[ -n $line ]] || continue
		key=${line%%=*}
		value=${line#*=}
		case "$key" in
		os_prefix) prefix=$value ;;
		kernel) kernel=$value ;;
		cmdline) cmdline=$value ;;
		initramfs) initramfs=${value%% *} ;;
		overlay_prefix) overlay_prefix=$value ;;
		kernel_watchdog_timeout) boot_watchdog=$value ;;
		device_tree) device_tree=$value ;;
		dtoverlay)
			name=${value%%[,:]*}
			[[ -z $name ]] || overlays+=("$name")
			;;
		esac
	done <<< "$settings"
	boot_overlays=()
	for name in ${overlays[@]+"${overlays[@]}"}; do
		boot_overlays+=("$prefix$overlay_prefix$name.dtbo")
	done
	boot_config=$config
	boot_prefix=$prefix
	boot_device_tree=$device_tree
	if [[ -z $kernel ]]; then
		kernel=kernel8.img
		fat_has "${prefix}kernel_2712.img" && kernel=kernel_2712.img
	fi
	for f in "$kernel" "$cmdline" ${initramfs:+"$initramfs"}; do
		fat_has "$prefix$f" || { echo "$config names $prefix$f, which the boot partition lacks" >&2; return 1; }
	done
	boot_dir="$state/boot"
	rm -rf "${boot_dir:?}"
	mkdir -p "$boot_dir"
	mcopy -n -i "$fat" "::$prefix$kernel" "$boot_dir/kernel"
	boot_kernel="$boot_dir/kernel"
	boot_initramfs=""
	if [[ -n $initramfs ]]; then
		mcopy -n -i "$fat" "::$prefix$initramfs" "$boot_dir/initramfs"
		boot_initramfs="$boot_dir/initramfs"
	fi
	out=""
	image_cmdline=""
	boot_from=""
	# A command line in a fixed-size bay: its text, then zeros.
	for arg in $(mtype -i "$fat" "::$prefix$cmdline" | tr -d '\r\000'); do
		case "$arg" in
		*.src.rpi-boot-mode-"$boot_mode"=/*) boot_from=${arg#*=} ;;
		esac
		image_cmdline+="${image_cmdline:+ }$arg"
		case "$arg" in
		console=serial0,* | console=serial0) arg="console=ttyAMA0${arg#console=serial0}" ;;
		console=*) continue ;;
		esac
		out+="${out:+ }$arg"
	done
	boot_cmdline=$out
	boot_source="$config: ${prefix}$kernel${initramfs:+, $prefix$initramfs}, $prefix$cmdline"
}

# The machine. With "probe" as $1 it is for a QEMU that starts no guest
# (dumpdtb, info qtree): its network is user mode with no forwards, so a
# probe binds no host port and two runs can probe at once. The guest's
# hardware, and so its device tree, is the same either way.
machine_args() {
	local fwd netdev=tap,id=net0,ifname=qtap0,script=no,downscript=no
	if [[ ${1:-} == probe ]]; then
		netdev=user,id=net0
	elif [[ $net == user ]]; then
		netdev=user,id=net0
		for fwd in "${hostfwds[@]}"; do
			netdev+=",hostfwd=tcp::${fwd%%:*}-:${fwd##*:}"
		done
	fi
	printf '%s\n' -M virt,gic-version=3 -cpu "$cpu" -smp "$smp" -m "$mem" \
		-accel tcg,thread=multi -nographic
	if [[ $profile == board ]]; then
		# Paused at the guest's restart, so the mailbox page is saved first
		# (the events listener saves it and quits QEMU).
		printf '%s\n' -action reboot=shutdown,shutdown=pause
	else
		printf '%s\n' -no-reboot
	fi
	printf '%s\n' -drive "if=none,id=disk0,format=raw,file=$disk,discard=unmap"
	if [[ $profile == board ]]; then
		printf '%s\n' -device sdhci-pci \
			-device "emmc,drive=disk0,boot-partition-size=$emmc_boot,rpmb-partition-size=$emmc_rpmb"
	else
		printf '%s\n' -device virtio-blk-device,drive=disk0
	fi
	printf '%s\n' -netdev "$netdev" -device "virtio-net-pci,netdev=net0,mac=$mac" \
		-device virtio-rng-pci
	[[ $watchdog -eq 0 ]] || printf '%s\n' -device i6300esb
	[[ -z $usb_host ]] || printf '%s\n' -device "vhost-vsock-pci,guest-cid=$usb_cid_device"
}

# The virt-mmio transport the disk is on: its base address, from QEMU's own
# device tree of buses.
disk_transport() {
	local args
	mapfile -t args < <(machine_args probe)
	printf 'info qtree\nquit\n' |
		"$qemu" "${args[@]}" -S -display none -serial none -monitor stdio 2> /dev/null |
		awk '/^ *mmio [0-9a-f]+\// { split($2, a, "/"); base = a[1] }
			/dev: virtio-blk-device/ { sub(/^0+/, "", base); print base; exit }'
}

# The board overlay's marker in the virt tree, from the dtoverlay= files
# plan_boot found (the last marker wins, as the overlays apply in order).
# Sets marker_note to what was done, for the boot's record.
emulate_marker() {
	local file dtbo="$state/overlay.dtbo" fragment board="" digest="" from="" b d why=()
	for file in ${boot_overlays[@]+"${boot_overlays[@]}"}; do
		if ! fat_has "$file"; then
			why+=("$file is not on the boot partition")
			continue
		fi
		mcopy -n -i "$fat" "::$file" "$dtbo"
		local found=0
		for fragment in $(fdtget -l "$dtbo" / 2> /dev/null); do
			[[ $(fdtget -t s "$dtbo" "/$fragment" target-path 2> /dev/null) == / ]] || continue
			b=$(fdtget -t s "$dtbo" "/$fragment/__overlay__/lemnos" lemnos,board 2> /dev/null) || continue
			d=$(fdtget -t s "$dtbo" "/$fragment/__overlay__/lemnos" lemnos,overlay-sha256 2> /dev/null) || continue
			board=$b digest=$d from="$file /$fragment" found=1
		done
		[[ $found -eq 1 ]] || why+=("$file has no marker fragment")
		rm -f "$dtbo"
	done
	if [[ -n $from ]]; then
		fdtput -p -t s "$state/virt.dtb" /lemnos lemnos,board "$board"
		fdtput -t s "$state/virt.dtb" /lemnos lemnos,overlay-sha256 "$digest"
		marker_note="board overlay marker: emulated from $from (lemnos,board \"$board\", lemnos,overlay-sha256 $digest)"
	elif [[ ${#boot_overlays[@]} -eq 0 ]]; then
		marker_note="board overlay marker: none, $boot_config names no dtoverlay="
	else
		marker_note="board overlay marker: none, $(IFS=';'; echo "${why[*]}" | sed 's/;/; /g')"
	fi
}

# A block of the board in the image's own device trees, $1 one of:
# - pm, the power-management block, whose watchdog the firmware arms:
#   "<path> <address> <size>";
# - udc, the SoC's dwc2: "<path> <address> <size> <how>", how being
#   "enabled by ..." or "disabled: ...", from the base tree's status and
#   dr_mode and the boot's dtoverlay= files' fragments that target it.
# The address and size are the CPU's (through every parent's ranges). Empty
# when no tree has one; fails when they disagree.
image_node() {
	local kind=$1 files=() file dir overlays=() k=0
	rm -rf "$state/image-dt"
	mkdir -p "$state/image-dt"
	if [[ -n $boot_device_tree ]]; then
		files=("$boot_prefix$boot_device_tree")
	else
		dir=${boot_prefix%/}
		while read -r file; do
			files+=("${dir:+$dir/}$file")
		done < <(mdir -b -i "$fat" "::${dir:-/}" 2> /dev/null | sed 's#.*/##' | grep -i '\.dtb$' || true)
	fi
	local n=0 got=()
	for file in ${files[@]+"${files[@]}"}; do
		fat_has "$file" || continue
		n=$((n + 1))
		mcopy -n -i "$fat" "::$file" "$state/image-dt/$n.dtb"
		got+=("$state/image-dt/$n.dtb")
	done
	[[ ${#got[@]} -gt 0 ]] || return 0
	for file in ${boot_overlays[@]+"${boot_overlays[@]}"}; do
		fat_has "$file" || continue
		k=$((k + 1))
		mcopy -n -i "$fat" "::$file" "$state/image-dt/ov-$k.dtbo"
		overlays+=("$state/image-dt/ov-$k.dtbo=$file")
	done
	python3 - "$kind" "${got[@]}" -- ${overlays[@]+"${overlays[@]}"} <<'FDT'
import struct, sys

def nodes(blob):
    """(path, props) for every node of a flattened device tree."""
    magic, _, off_struct, off_strings = struct.unpack(">IIII", blob[:16])
    if magic != 0xD00DFEED:
        sys.exit("not a device tree")
    pos, stack, out = off_struct, [], []
    def name_at(o):
        return blob[off_strings + o : blob.index(b"\0", off_strings + o)].decode()
    while True:
        (token,) = struct.unpack(">I", blob[pos : pos + 4])
        pos += 4
        if token == 1:
            end = blob.index(b"\0", pos)
            name = blob[pos:end].decode()
            pos = (end + 4) & ~3
            stack.append((name, {}))
            out.append(("/" + "/".join(n for n, _ in stack[1:]), stack[-1][1]))
        elif token == 2:
            stack.pop()
        elif token == 3:
            size, nameoff = struct.unpack(">II", blob[pos : pos + 8])
            pos += 8
            stack[-1][1][name_at(nameoff)] = blob[pos : pos + size]
            pos = (pos + size + 3) & ~3
        elif token == 4:
            continue
        elif token == 9:
            return out

def cells(data, n):
    return [struct.unpack(">" + "I" * n, data[i : i + 4 * n]) for i in range(0, len(data), 4 * n)]

def number(cs):
    v = 0
    for c in cs:
        v = (v << 32) | c
    return v

def text(data):
    return data.rstrip(b"\0").decode(errors="replace") if data is not None else None

kind = sys.argv[1]
sep = sys.argv.index("--")
dtbs, overlays = sys.argv[2:sep], [o.split("=", 1) for o in sys.argv[sep + 1 :]]
COMPATIBLE = {"pm": {"brcm,bcm2712-pm", "brcm,bcm2835-pm"}, "udc": {"brcm,bcm2835-usb", "snps,dwc2"}}[kind]

def enabled(tree, path):
    """How the base tree and the boot's overlays leave the node: on or off, and why."""
    props = tree[path]
    status, mode = text(props.get("status")) or "okay", text(props.get("dr_mode")) or "otg"
    by = "the base tree"
    symbols = tree.get("/__symbols__", {})
    for local, name in overlays:
        ov = dict(nodes(open(local, "rb").read()))
        fixups = {}
        for label, refs in ov.get("/__fixups__", {}).items():
            for ref in text(refs).split("\0"):
                where, prop, _ = ref.split(":")
                if prop == "target" and label in symbols:
                    fixups[where] = text(symbols[label])
        for frag, fprops in ov.items():
            if frag.count("/") != 1 or frag + "/__overlay__" not in ov:
                continue
            target = text(fprops.get("target-path")) or fixups.get(frag)
            if target != path:
                continue
            over = ov[frag + "/__overlay__"]
            if "status" in over:
                status, by = text(over["status"]), f"{name} {frag}"
            if "dr_mode" in over:
                mode = text(over["dr_mode"])
    if status not in ("okay", "ok"):
        return f"disabled: status \"{status}\" (from {by})"
    if mode == "host":
        return f"disabled: dr_mode \"host\" (status from {by})"
    return f"enabled by {by}, dr_mode {mode}"

found = set()
for file in dtbs:
    tree = dict(nodes(open(file, "rb").read()))
    def prop_int(path, name, default):
        data = tree.get(path, {}).get(name)
        return struct.unpack(">I", data)[0] if data else default
    for path, props in tree.items():
        compatible = set(props.get("compatible", b"").decode(errors="replace").split("\0"))
        if not compatible & COMPATIBLE or "reg" not in props:
            continue
        parent = path.rsplit("/", 1)[0] or "/"
        ac, sc = prop_int(parent, "#address-cells", 2), prop_int(parent, "#size-cells", 1)
        reg = cells(props["reg"], ac + sc)[0]
        address, size = number(reg[:ac]), number(reg[ac:])
        # Through each parent's ranges up to the root.
        node = parent
        while node != "/":
            up = node.rsplit("/", 1)[0] or "/"
            if "ranges" not in tree[node]:
                sys.exit(f"{path}: {node} has no ranges: no CPU address")
            rng = tree[node]["ranges"]
            if rng:
                cac = prop_int(node, "#address-cells", 2)
                pac = prop_int(up, "#address-cells", 2)
                csc = prop_int(node, "#size-cells", 1)
                for r in cells(rng, cac + pac + csc):
                    child, parent_at, span = number(r[:cac]), number(r[cac : cac + pac]), number(r[cac + pac :])
                    if child <= address < child + span:
                        address = address - child + parent_at
                        break
                else:
                    sys.exit(f"{path}: {address:#x} is outside {node}'s ranges")
            node = up
        found.add((path, address, size, enabled(tree, path) if kind == "udc" else ""))
what = {"pm": "the power-management block", "udc": "the USB device controller"}[kind]
if len(found) > 1:
    sys.exit(f"the image's device trees disagree on {what}: " + "; ".join(f"{p} {a:#x} {h}" for p, a, _, h in sorted(found)))
for path, address, size, how in found:
    print(path, f"{address:#x}", f"{size:#x}", how)
FDT
}

# Simple buses for the parents of the node path $1 where the virt tree has
# none, so a node there has its own reg as the CPU address.
fdt_parents() {
	local part at=""
	for part in $(tr '/' ' ' <<< "${1%/*}"); do
		at+="/$part"
		if ! fdtget "$state/virt.dtb" "$at" compatible > /dev/null 2>&1; then
			fdtput -p -t s "$state/virt.dtb" "$at" compatible simple-bus
			fdtput -t x "$state/virt.dtb" "$at" '#address-cells' 2
			fdtput -t x "$state/virt.dtb" "$at" '#size-cells' 2
			fdtput -t x "$state/virt.dtb" "$at" ranges
		fi
	done
}

fdt_reg() {
	fdtput -t x "$state/virt.dtb" "$1" reg $(printf '%x ' $(($2 >> 32)) $(($2 & 0xffffffff)) $(($3 >> 32)) $(($3 & 0xffffffff)))
}

# The firmware's watchdog node (see the board profile): at the image's path,
# its parents made simple buses where the virt tree has none.
firmware_watchdog() {
	local path address size
	read -r path address size <<< "$1"
	fdt_parents "$path"
	fdtput -p -t s "$state/virt.dtb" "$path" compatible gaia,firmware-watchdog
	fdt_reg "$path" "$address" "$size"
	fdtput -t x "$state/virt.dtb" "$path" timeout-sec "$(printf %x "$boot_watchdog")"
	# bcm2835_wdt's, the driver both power-management compatibles bind.
	fdtput -t s "$state/virt.dtb" "$path" gaia,identity "Broadcom BCM2835 Watchdog timer"
	fdtput -t x "$state/virt.dtb" "$path" gaia,max-hw-heartbeat-ms "$(printf %x 15999)"
	[[ $watchdog_scale -eq 100 ]] || fdtput -t x "$state/virt.dtb" "$path" gaia,time-scale-percent "$(printf %x "$watchdog_scale")"
}

# The UDC's node (see the board profile) at the image's dwc2 path; with a
# stock host, the vsock port it links to.
virtual_udc() {
	local path address size
	read -r path address size _ <<< "$1"
	fdt_parents "$path"
	fdtput -p -t s "$state/virt.dtb" "$path" compatible gaia,virtual-udc
	fdt_reg "$path" "$address" "$size"
	fdtput -t x "$state/virt.dtb" "$path" gaia,endpoints "$(printf %x "$udc_eps")"
	[[ -z $usb_host ]] || fdtput -t x "$state/virt.dtb" "$path" gaia,vsock-port "$(printf %x "$usb_port_device")"
}

# The firmware mailbox stand-in's node (scripts/qemu-virt-kernel/0004): its
# record page, the last page of guest RAM, reserved (no-map) so the kernel
# leaves it to the stand-in. The page is the runner's, nothing on a board.
firmware_mailbox() {
	local dtb="$state/virt.dtb" hi lo
	hi=$(printf %x $((mbox_addr >> 32)))
	lo=$(printf %x $((mbox_addr & 0xffffffff)))
	fdtput -c "$dtb" /reserved-memory
	fdtput -t x "$dtb" /reserved-memory '#address-cells' 2
	fdtput -t x "$dtb" /reserved-memory '#size-cells' 2
	fdtput "$dtb" /reserved-memory ranges
	fdtput -c "$dtb" "/reserved-memory/gaia-mailbox@$(printf %x "$mbox_addr")"
	fdtput -t x "$dtb" "/reserved-memory/gaia-mailbox@$(printf %x "$mbox_addr")" reg "$hi" "$lo" 0 1000
	fdtput "$dtb" "/reserved-memory/gaia-mailbox@$(printf %x "$mbox_addr")" no-map
	fdtput -c "$dtb" "/gaia-firmware-mailbox@$(printf %x "$mbox_addr")"
	fdtput -t s "$dtb" "/gaia-firmware-mailbox@$(printf %x "$mbox_addr")" compatible gaia,firmware-mailbox
	fdtput -t x "$dtb" "/gaia-firmware-mailbox@$(printf %x "$mbox_addr")" reg "$hi" "$lo" 0 1000
}

# The mailbox page a boot left ($1, as QEMU saved it), read: one line,
# "orders N order V clears N clear V asked N refused N", or nothing when the
# page has no record (no stand-in ran, or QEMU saved nothing).
mailbox_record() {
	[[ -s $1 ]] || return 0
	python3 - "$1" <<'MBOX'
import struct, sys
data = open(sys.argv[1], "rb").read(32)
if len(data) < 32:
    sys.exit(0)
magic, version, orders, order, clears, clear, asked, refused = struct.unpack("<8I", data)
if magic != 0x424D5647 or version != 1:
    sys.exit(0)
print(f"orders {orders} order {order} clears {clears} clear {clear} asked {asked} refused {refused}")
MBOX
}

# The virt machine's device tree with /chosen/bootloader/tryboot set to $1,
# the boot mode $2, the board's serial number, and the disk's node at the
# boot source's path $3 when there is one.
make_dtb() {
	local args base
	mapfile -t args < <(machine_args probe)
	"$qemu" "${args[@]}" -machine "dumpdtb=$state/virt.dtb" > /dev/null
	fdtput -p -t x "$state/virt.dtb" /chosen/bootloader tryboot "$1"
	fdtput -t x "$state/virt.dtb" /chosen/bootloader boot-mode "$(printf %x "$2")"
	fdtput -t s "$state/virt.dtb" / serial-number "$serial"
	if [[ $profile == board ]]; then
		fdtput -t x "$state/virt.dtb" /chosen/bootloader count "$(printf %x "$count")"
		fdtput -t x "$state/virt.dtb" /chosen/bootloader rsts "$(printf %x "$rsts")"
		[[ -z $fat_part ]] || fdtput -t x "$state/virt.dtb" /chosen/bootloader partition "$(printf %x "$fat_part")"
		firmware_mailbox
	fi
	emulate_marker
	move_node "${3:-$emmc_at}" || return 1
	if [[ $profile == board ]]; then
		firmware_wdt=""
		if [[ -n $boot_watchdog ]]; then
			[[ $boot_watchdog =~ ^[0-9]+$ && $boot_watchdog -gt 0 ]] || { echo "$boot_config: kernel_watchdog_timeout=$boot_watchdog is not a number of seconds" >&2; return 1; }
			firmware_wdt=$(image_node pm) || return 1
			[[ -n $firmware_wdt ]] || { echo "$boot_config sets kernel_watchdog_timeout, and the image's device trees have no power-management block (brcm,bcm2712-pm or brcm,bcm2835-pm) for the firmware's watchdog" >&2; return 1; }
			firmware_watchdog "$firmware_wdt"
		fi
		udc=$(image_node udc) || return 1
		local how=${udc#* * * }
		if [[ -n $udc && $how == enabled* ]]; then
			virtual_udc "$udc"
		elif [[ -n $usb_host ]]; then
			[[ -n $udc ]] || udc="no dwc2 (brcm,bcm2835-usb or snps,dwc2)"
			echo "--usb-host: the image's device trees have no USB device controller for it: $udc" >&2
			return 1
		fi
	fi
}

# Moves the disk's node (the PCI host's in the board profile) to the boot
# source's path $1, and checks it there.
move_node() {
	[[ -n $1 ]] || return 0
	local node base
	if [[ $profile == board ]]; then
		# The eMMC's controller is on PCI: the PCI host's node moves.
		node=$(fdtget -l "$state/virt.dtb" / | grep -m1 '^pcie@' || true)
		[[ -n $node ]] || { echo "the virt device tree has no PCI host node" >&2; return 1; }
	else
		base=$(disk_transport)
		[[ -n $base ]] || { echo "QEMU did not say which virtio-mmio transport the disk is on" >&2; return 1; }
		node="virtio_mmio@$base"
	fi
	dtc -q -I dtb -O dts -o "$state/virt.dts" "$state/virt.dtb"
	python3 - "$state/virt.dts" "$node" "$1" <<'MOVE'
import sys
path, node, to = sys.argv[1], sys.argv[2], sys.argv[3]
lines = open(path).read().split("\n")
start = next(i for i, l in enumerate(lines) if l.strip() == node + " {")
indent = lines[start][: len(lines[start]) - len(lines[start].lstrip())]
end = next(i for i in range(start + 1, len(lines)) if lines[i] == indent + "};")
body = [l.strip() for l in lines[start + 1 : end]]
del lines[start : end + 1]
parts = [p for p in to.split("/") if p]
text = []
for depth, part in enumerate(parts):
    pad = "\t" * (depth + 1)
    text.append(pad + part + " {")
    if depth < len(parts) - 1:
        text += [pad + "\t" + p for p in ("compatible = \"simple-bus\";", "#address-cells = <0x02>;", "#size-cells = <0x02>;", "ranges;")]
    else:
        text += [pad + "\t" + p for p in body]
for depth in reversed(range(len(parts))):
    text.append("\t" * (depth + 1) + "};")
root_end = max(i for i, l in enumerate(lines) if l == "};")
lines[root_end:root_end] = text
open(path, "w").write("\n".join(lines))
MOVE
	dtc -q -I dts -O dtb -o "$state/virt.dtb" "$state/virt.dts"
	# Where the guest will look for it: there, and the disk's.
	local compatible reg
	compatible=$(fdtget "$state/virt.dtb" "$1" compatible 2> /dev/null || true)
	if [[ $profile == board ]]; then
		[[ $compatible == pci-host-ecam-generic ]] && return 0
		echo "the device tree has no PCI host node (the eMMC's controller) at $1: compatible '$compatible'" >&2
		return 1
	fi
	reg=$(fdtget -t x "$state/virt.dtb" "$1" reg 2> /dev/null || true)
	if [[ $compatible != "virtio,mmio" || " $reg " != *" $base "* ]]; then
		echo "the device tree has no virtio-mmio node for the disk (transport $base) at $1: compatible '$compatible', reg '$reg'" >&2
		return 1
	fi
}

if [[ $ramdisk -eq 1 ]]; then
	# What the EEPROM loads: boot.img, read from a copy.
	rm -f "$state/boot.img"
	cp "$image/boot.img" "$state/boot.img"
	chmod a-w "$state/boot.img"
	fat="$state/boot.img"
	fat_part=""
	mtype -i "$fat" ::config.txt > /dev/null 2>&1 || { echo "$image/boot.img is not a FAT image with a config.txt" >&2; exit 1; }
else
	read -r fat_at fat_part < <(fat_offset) || true
	[[ -n ${fat_at:-} ]] || { echo "$image has no FAT boot partition" >&2; exit 1; }
	fat="$disk@@$fat_at"
fi

if [[ $new_copy -eq 1 && -n $ssh_key && $ssh_key != none ]]; then
	[[ -r $ssh_key ]] || { echo "cannot read --ssh-key $ssh_key" >&2; exit 2; }
	fat_has board || mmd -i "$fat" ::board
	mcopy -o -i "$fat" "$ssh_key" ::board/authorized_keys
	echo "== root's SSH key on the guest: $ssh_key (board/authorized_keys)" >&2
fi

count=$boot_count
# The firmware's boot count (8 bits; +1 at each boot, a mailbox set stores its
# value) and a pending one-shot RPIBOOT order. MODELLED from Lemnos's notes
# (docs/slots.md, "The count's life"), not from the board.
fw_count=$boot_count
rpiboot_next=0
case "$mem" in
*[Gg]) mem_bytes=$((${mem%[Gg]} << 30)) ;;
*[Mm]) mem_bytes=$((${mem%[Mm]} << 20)) ;;
*) mem_bytes=$((mem << 20)) ;;
esac
# The last page of guest RAM (virt's RAM starts at 0x40000000).
mbox_addr=$((0x40000000 + mem_bytes - 0x1000))
boots=0
trials=0
# Whether the trial arguments go on this tryboot (the $trials-th of the run).
trial_faulted() {
	[[ ${#trial_at[@]} -eq 0 ]] && return 0
	local n
	for n in "${trial_at[@]}"; do [[ $n -eq $trials ]] && return 0; done
	return 1
}
# Whether seccomp with filters is on in the kernel $1, from the
# configuration it embeds (CONFIG_IKCONFIG: the gzipped .config between
# IKCFG_ST and IKCFG_ED): on, off, or unknown when it embeds none. A
# gzipped kernel is read through gzip.
kernel_seccomp() {
	local image=$1 read=(cat) offset config
	[[ $(od -An -tx1 -N2 "$image" | tr -d ' \n') != 1f8b ]] || read=(gzip -dc)
	offset=$("${read[@]}" < "$image" 2>/dev/null | grep -abo IKCFG_ST | head -n1 | cut -d: -f1 || true)
	if [[ -z $offset ]]; then
		echo unknown
		return
	fi
	# gzip stops at the end of the embedded stream and warns of the bytes after.
	config=$("${read[@]}" < "$image" 2>/dev/null | tail -c +$((offset + 9)) 2>/dev/null | gzip -dc 2>/dev/null || true)
	if [[ -z $config ]]; then
		echo unknown
	elif grep -qx 'CONFIG_SECCOMP=y' <<<"$config" && grep -qx 'CONFIG_SECCOMP_FILTER=y' <<<"$config"; then
		echo on
	else
		echo off
	fi
}
ram_now=$ramdisk
while :; do
	if [[ $rpiboot_next -eq 1 ]]; then
		# The firmware's one-shot reboot order: RPIBOOT at this boot only.
		rpiboot_next=0
		rm -f "$state/tryboot-next"
		if [[ $ramdisk -eq 0 ]]; then
			echo "== RPIBOOT (the firmware's one-shot order from boot $boots): the firmware waits for a USB host to serve it, and this run has no RAM-boot set to serve; stopping" >&2
			exit 0
		fi
		fat="$state/boot.img"
		fat_part=""
		ram_now=1
		boot_mode=3
		echo "== RPIBOOT (the firmware's one-shot order from boot $boots): the RAM-boot set again, $image" >&2
	elif [[ $ram_now -eq 1 && $boots -gt 0 ]]; then
		# After the RAM boot, a restart: the firmware boots the eMMC.
		read -r fat_at fat_part < <(fat_offset) || true
		if [[ -z ${fat_at:-} ]]; then
			echo "== the eMMC has no FAT boot partition after the RAM boot: the firmware would go on to its next boot mode; stopping" >&2
			exit 0
		fi
		fat="$disk@@$fat_at"
		ram_now=0
		boot_mode=1
		echo "== the eMMC's boot partition (partition $fat_part), after the RAM boot" >&2
	fi
	if [[ $profile == board ]]; then
		# The firmware's count of boots since power-on, and the reset status:
		# a power-on first, a restart after.
		fw_count=$(((fw_count + 1) % 256))
		count=$fw_count
		rsts=0x20
		[[ $boots -gt 0 ]] || rsts=0x1000
	fi
	this_tryboot=0
	if [[ -e $state/tryboot-next ]]; then
		this_tryboot=1
		rm -f "$state/tryboot-next"
	fi
	plan_boot "$this_tryboot"
	boot_cmdline+="${append:+ $append}"
	[[ $this_tryboot -eq 0 ]] || trials=$((trials + 1))
	if [[ $this_tryboot -eq 1 && -n $trial_append ]] && trial_faulted; then
		boot_cmdline+=" $trial_append"
	fi
	[[ -z $kernel_override ]] || boot_kernel=$kernel_override
	mapfile -t args < <(machine_args)
	args+=(-kernel "$boot_kernel" -append "$boot_cmdline")
	[[ -z $boot_initramfs ]] || args+=(-initrd "$boot_initramfs")
	args+=(-qmp "unix:$state/qmp.sock,server=on,wait=off")
	if [[ $print_only -eq 1 ]]; then
		echo "tryboot: $this_tryboot"
		echo "boot count: $count"
		echo "boot mode: $boot_mode"
		echo "profile: $profile"
		if [[ $profile == board ]]; then
			echo "disk: emmc, user area $emmc_user bytes, boot0 and boot1 $emmc_boot bytes, rpmb $emmc_rpmb bytes"
			echo "rsts: $rsts"
			echo "partition: ${fat_part:-none (a RAM boot)}"
			[[ $ram_now -eq 0 ]] || echo "ram boot: $image/config.txt (boot_ramdisk=1), boot.img sha256 $(sha256sum < "$fat" | cut -d' ' -f1)"
			echo "emmc at: ${boot_from:-${emmc_at:-not moved}}"
			echo "kernel_watchdog_timeout: ${boot_watchdog:-none}"
			echo "firmware mailbox: record page $(printf 0x%x "$mbox_addr")"
		fi
		echo "boot source: ${boot_from:-none}"
		echo "from: $boot_source"
		echo "kernel: $boot_kernel"
		echo "initramfs: ${boot_initramfs:-none}"
		echo "watchdog: $([[ $watchdog -eq 1 ]] && echo i6300esb || echo "none (--no-watchdog)")"
		echo "seccomp: $(kernel_seccomp "$boot_kernel")"
		echo "cmdline: $boot_cmdline"
		echo "overlays: ${boot_overlays[*]:-none}"
		[[ -z $usb_host_forward ]] || echo "usb host: $usb_host_forward_note"
		[[ -z $usb_host ]] || echo "usb host: $usb_host; waits $usb_host_wait s for the gadget to link and $usb_host_wait s for its network${usb_host_connect:+, then connects to TCP $usb_host_connect on the lease server}; its command line: $usb_host_cmdline"
		printf 'qemu:'
		printf ' %q' "$qemu" "${args[@]}" -dtb "$state/virt.dtb" "${qemu_extra[@]}"
		echo
		exit 0
	fi
	make_dtb "$this_tryboot" "$boot_mode" "$boot_from"
	if [[ $dtb_only -eq 1 ]]; then
		echo "$marker_note"
		echo "$state/virt.dtb"
		exit 0
	fi
	boots=$((boots + 1))
	# What this boot takes that is not the image's.
	{
		whose="the image's"
		[[ -z $kernel_override ]] || whose="--kernel; not the image's"
		echo "kernel $boot_kernel sha256 $(sha256sum < "$boot_kernel" | cut -d' ' -f1) ($whose)"
		echo "device tree $state/virt.dtb sha256 $(sha256sum < "$state/virt.dtb" | cut -d' ' -f1) (the virt machine's; not the image's)"
		echo "$marker_note"
		if [[ $profile == board ]]; then
			if [[ $ram_now -eq 1 ]]; then
				echo "ram boot: $image/config.txt says boot_ramdisk=1; boot.img sha256 $(sha256sum < "$fat" | cut -d' ' -f1) ($image/boot.img)"
				echo "disk: QEMU emmc on sdhci-pci, blank, user area $emmc_user bytes (a power of two; not the board's size), boot0/boot1 $emmc_boot bytes, rpmb $emmc_rpmb bytes; its PCI host at ${emmc_at:-(not moved: --emmc-at)}"
			else
				echo "disk: QEMU emmc on sdhci-pci, user area $emmc_user bytes (a power of two; not the board's size), boot0/boot1 $emmc_boot bytes, rpmb $emmc_rpmb bytes; its PCI host at the boot source's path ${boot_from:-(none named)}"
				[[ $ramdisk -eq 0 ]] || echo "disk: the eMMC as the RAM boot left it, booted from its partition $fat_part; NOT like the board: QEMU's eMMC writes at the host file's speed"
			fi
			echo "firmware: count $count, rsts $rsts, partition ${fat_part:-none (a RAM boot)}, boot-mode $boot_mode, tryboot $this_tryboot"
			echo "firmware: the count is MODELLED from Lemnos's notes (docs/slots.md), not from the board: +1 at each boot, 8 bits, a mailbox set (0x0003808d) stores its value for the next boot to add 1 to"
			echo "firmware mailbox: /dev/vcio stand-in (qemu-virt-kernel/0004), node gaia,firmware-mailbox, record page $(printf 0x%x "$mbox_addr") (reserved; saved by QEMU at the guest's restart, the runner's mechanism, nothing on the board)"
			if [[ -n $firmware_wdt ]]; then
				echo "firmware watchdog: armed, $boot_watchdog s (kernel_watchdog_timeout in $boot_config), node gaia,firmware-watchdog at ${firmware_wdt%% *} (the image's power-management block, CPU address ${firmware_wdt#* })"
				[[ $watchdog_scale -eq 100 ]] || echo "firmware watchdog: NOT like the board: its hardware counts $watchdog_scale% of each second asked (--watchdog-scale), for a guest slower than the board"
			else
				echo "firmware watchdog: none ($boot_config sets no kernel_watchdog_timeout)"
			fi
			if [[ ${udc#* * * } == enabled* ]]; then
				echo "usb device controller: usbip-vudc, node gaia,virtual-udc at ${udc%% *} (the image's dwc2, CPU address $(cut -d' ' -f2,3 <<< "$udc"); ${udc#* * * }), $udc_eps endpoints per direction as the board's dwc2"
				echo "usb device controller: NOT like the board: no dwc2 hardware; the device is served over USB/IP, at high speed"
				if [[ -n $usb_host ]]; then
					echo "usb host: the stock host in $usb_host, over vsock (guest CIDs $usb_cid_device and $usb_cid_host, relay ports $usb_port_device and $usb_port_host); its log $state/boot-$((boots)).usb-host.log"
					echo "usb host: waits $usb_host_wait s for the gadget to link and $usb_host_wait s for its network${usb_host_connect:+, then connects to TCP $usb_host_connect on the lease server}; its command line: $usb_host_cmdline"
					[[ -z $usb_host_forward ]] || echo "usb host: $usb_host_forward_note; NOT like the board: the PC reaches the board's network through the stock host, not through an NCM interface of its own"
					sed 's/^/usb host: /' "$usb_host/SOURCES" 2> /dev/null || true
				else
					echo "usb host: none plugged in (--usb-host)"
				fi
			else
				[[ -n $udc ]] || udc="no dwc2 in the image's device trees"
				echo "usb device controller: none ($udc)"
			fi
		fi
		if [[ $watchdog -eq 1 ]]; then
			echo "watchdog: i6300esb attached"
		else
			echo "watchdog: NONE, left out (--no-watchdog); a board has one"
		fi
		echo "seccomp: $(kernel_seccomp "$boot_kernel")"
		[[ -z $boot_initramfs ]] || echo "initramfs from the image sha256 $(sha256sum < "$boot_initramfs" | cut -d' ' -f1)"
		if [[ $boot_cmdline == "$image_cmdline" ]]; then
			echo "command line: the image's"
		else
			echo "command line: NOT the image's: booted '$boot_cmdline', the image's '$image_cmdline'"
		fi
	} > "$state/boot-$boots.replaced"
	log="$state/boot-$boots.log"
	echo "== boot $boots (tryboot $this_tryboot) from $boot_source; serial log $log" >&2
	echo "== $marker_note" >&2
	if [[ -t 0 ]]; then
		args+=(-chardev "stdio,id=con,mux=on,signal=on,logfile=$log" -serial chardev:con -mon chardev=con)
	else
		args+=(-chardev "socket,id=con,path=$state/console.sock,server=on,wait=off,logfile=$log"
			-serial chardev:con -monitor none)
	fi
	# QEMU's events, from before the first instruction: QEMU waits for this
	# listener on its socket.
	events="$state/boot-$boots.events"
	rm -f "$state/qmp-events.sock"
	rm -f "$state/boot-$boots.mailbox"
	mbox_args=()
	[[ $profile != board ]] || mbox_args=("$mbox_addr" "$state/boot-$boots.mailbox")
	python3 - "$state/qmp-events.sock" "$events" ${mbox_args[@]+"${mbox_args[@]}"} <<'QMP' &
import json, socket, sys, time
path, out = sys.argv[1], sys.argv[2]
mailbox = sys.argv[3:5]
for _ in range(600):
    try:
        s = socket.socket(socket.AF_UNIX)
        s.connect(path)
        break
    except OSError:
        s.close()
        time.sleep(0.1)
else:
    sys.exit(f"no QMP events socket at {path}")
f = s.makefile("rw")
f.readline()
f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n")
f.flush()

def lines():
    # QEMU's lines until it ends. A guest that powers off ends QEMU with
    # the socket reset, not closed: that is the end too, not an error.
    while True:
        try:
            line = f.readline()
        except (ConnectionError, ValueError):
            return
        if not line:
            return
        yield line

with open(out, "w") as log:
    # QEMU starts the guest once this listener is connected.
    log.write(f"{time.time():.6f} START {{}}\n")
    log.flush()
    for line in lines():
        msg = json.loads(line)
        if "event" in msg:
            stamp = msg.get("timestamp", {})
            log.write(f"{stamp.get('seconds', 0)}.{stamp.get('microseconds', 0):06d} {msg['event']} {json.dumps(msg.get('data', {}))}\n")
            log.flush()
            if mailbox and msg["event"] == "SHUTDOWN" and msg.get("data", {}).get("guest"):
                # The board profile pauses at the guest's restart: the
                # mailbox page is saved, then QEMU quits.
                for cmd in ({"execute": "pmemsave", "arguments": {"val": int(mailbox[0]), "size": 4096, "filename": mailbox[1]}},
                            {"execute": "quit"}):
                    try:
                        f.write(json.dumps(cmd) + "\n")
                        f.flush()
                    except (ConnectionError, ValueError):
                        break
                    for reply in lines():
                        got = json.loads(reply)
                        if "event" in got:
                            log.write(f"0 {got['event']} {json.dumps(got.get('data', {}))}\n")
                        elif "return" in got or "error" in got:
                            if "error" in got:
                                log.write(f"0 QMP-ERROR {cmd['execute']} {json.dumps(got['error'])}\n")
                            break
                    log.flush()
QMP
	events_pid=$!
	usb_pids=()
	if [[ -n $usb_host ]]; then
		# The relay takes the UDC's connection first, then the stock host's,
		# and joins them. When either side closes (the gadget unbound, or the
		# host gone), it takes the next pair, for as long as the boot runs:
		# the UDC links again when the gadget pulls up, and the stock host
		# attaches again, as a board's host sees a disconnect and a new
		# enumeration. Each pair's start and end are in the relay's log.
		(
			trap '[[ -z ${pair:-} ]] || kill "$pair" 2> /dev/null; exit 0' TERM
			n=0
			while :; do
				n=$((n + 1))
				echo "relay $n: listening $(date -u +%T) (the UDC on vsock port $usb_port_device, then the stock host on $usb_port_host)"
				socat -d -d "VSOCK-LISTEN:$usb_port_device" "VSOCK-LISTEN:$usb_port_host" &
				pair=$!
				rc=0
				wait "$pair" || rc=$?
				echo "relay $n: ended $(date -u +%T), socat exit $rc"
				pair=""
				sleep 0.2
			done
		) > "$state/boot-$boots.usb-relay.log" 2>&1 &
		usb_pids+=($!)
		accel=tcg
		[[ ! -r /dev/kvm || ! -w /dev/kvm ]] || accel=kvm
		"$qemu_x86" -M "q35,accel=$accel" -m 512M -smp 2 -kernel "$usb_host/kernel" -initrd "$usb_host/initramfs.cpio.gz" \
			-append "$usb_host_cmdline" \
			-device "vhost-vsock-pci,guest-cid=$usb_cid_host" -display none -monitor none -no-reboot \
			-serial "file:$state/boot-$boots.usb-host.log" &
		usb_pids+=($!)
		# The stock host done: the board guest is quit, and the run ends.
		(
			while kill -0 "${usb_pids[1]}" 2> /dev/null; do sleep 1; done
			grep -aq '^stock-host: done' "$state/boot-$boots.usb-host.log" 2> /dev/null || exit 0
			: > "$state/usb-host-done"
			python3 - "$state/qmp.sock" <<'QUIT' || true
import json, socket, sys
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
f = s.makefile("rw")
f.readline()
for cmd in ("qmp_capabilities", "quit"):
    f.write(json.dumps({"execute": cmd}) + "\n")
    f.flush()
    f.readline()
QUIT
		) &
		usb_pids+=($!)
		if [[ -n $usb_host_forward ]]; then
			socat "TCP-LISTEN:${usb_host_forward%%:*},bind=127.0.0.1,reuseaddr,fork" "VSOCK-CONNECT:$usb_cid_host:$usb_forward_vport" \
				2> "$state/boot-$boots.usb-forward.log" &
			usb_pids+=($!)
			echo "== the PC's 127.0.0.1:${usb_host_forward%%:*} is forwarded to TCP ${usb_host_forward#*:} on the board's lease server" >&2
		fi
		echo "== the stock host is plugged in; its log $state/boot-$boots.usb-host.log, the relay's $state/boot-$boots.usb-relay.log" >&2
	fi
	rm -f "$state/usb-host-done"
	status=0
	# QEMU runs as a job the runner waits on, so a TERM or INT to the runner
	# ends this boot's QEMU, its event reader, the stock host, the relay and
	# the forward with it, not the runner alone (the console stays on the
	# runner's stdin and stdout).
	"$qemu" "${args[@]}" -qmp "unix:$state/qmp-events.sock,server=on,wait=on" -dtb "$state/virt.dtb" "${qemu_extra[@]}" <&0 &
	qemu_pid=$!
	trap 'kill "$qemu_pid" "$events_pid" ${usb_pids[@]+"${usb_pids[@]}"} 2> /dev/null; wait 2> /dev/null; echo "== stopped by a signal: QEMU and its helpers ended" >&2; exit 143' TERM INT
	wait "$qemu_pid" || status=$?
	trap - TERM INT
	wait "$events_pid" || true
	if [[ ${#usb_pids[@]} -gt 0 ]]; then
		kill "${usb_pids[@]}" 2> /dev/null || true
		wait "${usb_pids[@]}" 2> /dev/null || true
		# The last pair ends when the guest does: socat then sees a reset
		# and exits 1. Said in the log, so it is not read as a fault.
		echo "relay: the boot ended here. A pair that ended just before this with a reset (socat exit 1) ended because a guest went away, as every boot's last pair does; it is not a fault." >> "$state/boot-$boots.usb-relay.log"
		grep -a '^stock-host: ' "$state/boot-$boots.usb-host.log" | grep -v '^stock-host: kernel log' >&2 || echo "== the stock host logged nothing" >&2
	fi
	if [[ $status -ne 0 ]]; then
		echo "== QEMU exited with $status" >&2
		exit "$status"
	fi
	if [[ $profile == board ]]; then
		mbox=$(mailbox_record "$state/boot-$boots.mailbox")
		if [[ -n $mbox ]]; then
			echo "firmware mailbox: $mbox" >> "$state/boot-$boots.replaced"
			echo "== firmware mailbox, boot $boots: $mbox" >&2
			read -r _ m_orders _ m_order _ m_clears _ m_clear _ <<< "$mbox"
			if [[ $m_clears -gt 0 ]]; then
				fw_count=$((m_clear % 256))
				echo "== firmware mailbox: the boot count set to $m_clear (MODELLED: the next boot reads $(((fw_count + 1) % 256)))" >&2
			fi
			if [[ $m_orders -gt 0 && $m_order -eq 3 ]]; then
				rpiboot_next=1
			elif [[ $m_orders -gt 0 ]]; then
				echo "== firmware mailbox: reboot order $m_order is not one the stand-in knows (3 is RPIBOOT); not acted on" >&2
			fi
		fi
	fi
	if [[ -e $state/usb-host-done ]]; then
		echo "== stopped: the stock host is done" >&2
		exit 0
	elif grep -q ' WATCHDOG ' "$events" 2> /dev/null; then
		# The watchdog's reset: config.txt again (a pending tryboot is
		# forgotten, as after a panic).
		rm -f "$state/tryboot-next"
		echo "== restart by the watchdog, $(awk '$2 == "START" { t = $1 } $2 == "WATCHDOG" && t { printf "%.1f s after QEMU started the guest", $1 - t; exit }' "$events"): $(grep -m1 ' WATCHDOG ' "$events")" >&2
	elif grep -aq "Restarting system with command '[^']*tryboot" "$log"; then
		: > "$state/tryboot-next"
		echo "== restart into tryboot" >&2
	elif grep -aqE 'reboot: Restarting system|Rebooting in [0-9]+ seconds' "$log"; then
		echo "== restart" >&2
	else
		echo "== stopped" >&2
		exit 0
	fi
	if [[ $max_boots -gt 0 && $boots -ge $max_boots ]]; then
		echo "== stopping after $boots boots (--max-boots)" >&2
		exit 0
	fi
done
