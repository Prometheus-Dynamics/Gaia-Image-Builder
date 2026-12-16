#!/usr/bin/env bash
# Builds the stock host for scripts/qemu-rpi-slots.sh --usb-host: an x86_64
# guest that stands for a PC a board is plugged into, with its distribution's
# kernel and drivers as they are. It attaches the board profile's UDC
# (usbip-vudc, over vsock) to vhci_hcd and does what a host does with a
# plugged-in device; the result is its serial log (see
# scripts/qemu-stock-host/init).
#
#   scripts/qemu-stock-host.sh [--busybox FILE] <out>
#
# <out>/kernel and <out>/initramfs.cpio.gz are made, and <out>/SOURCES says
# where each byte came from (with SHA-256). The initramfs holds a static
# x86_64 busybox: by default the pinned one below, fetched once into the
# cache and checked against its SHA-256; or --busybox. Either is refused
# before anything is built when it lacks an applet the init runs
# (scripts/qemu-stock-host/check-busybox.sh, the list in
# scripts/qemu-stock-host/applets). Then the attach
# and forward helpers (scripts/qemu-stock-host/vhci-attach.rs and
# vsock-forward.rs, built with rustc for x86_64-unknown-linux-musl), the init, and the kernel's own modules for
# USB/IP's host side, CDC NCM, CDC ACM and virtio vsock, decompressed.
#
# Options:
#   --busybox FILE   another static x86_64 busybox (default: the pinned one,
#                    BusyBox 1.35.0 x86_64-linux-musl from busybox.net)
#
# The pinned busybox is cached in $GAIA_STOCK_HOST_CACHE (default
# ${XDG_CACHE_HOME:-~/.cache}/gaia/stock-host); curl fetches it when the
# cache has none. A cached file with another SHA-256 is refused.
#   --kernel FILE    the host kernel (default /boot/vmlinuz-$(uname -r))
#   --modules DIR    its modules (default /lib/modules/<its release>)
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
# The pinned busybox: busybox.net publishes no checksum, so this one is
# recorded here (fetched 2026-11-22; 402 applets).
pinned_url=https://busybox.net/downloads/binaries/1.35.0-x86_64-linux-musl/busybox
pinned_sha256=6e123e7f3202a8c1e9b1f94d8941580a25135382b99e8d3e34fb858bba311348
busybox=""
kernel=/boot/vmlinuz-$(uname -r)
modules=""
out=""
while [[ $# -gt 0 ]]; do
	case $1 in
	--busybox) busybox="$2"; shift 2 ;;
	--kernel) kernel="$2"; shift 2 ;;
	--modules) modules="$2"; shift 2 ;;
	-h | --help) sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "$0"; exit 0 ;;
	-*) echo "unknown option $1" >&2; exit 2 ;;
	*) out="$1"; shift ;;
	esac
done
[[ -n $out ]] || { echo "usage: $0 [--busybox FILE] <out>" >&2; exit 2; }
if [[ -n $busybox ]]; then
	[[ -r $busybox ]] || { echo "cannot read --busybox $busybox" >&2; exit 2; }
	busybox_from="--busybox $busybox"
else
	cache=${GAIA_STOCK_HOST_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/gaia/stock-host}
	busybox=$cache/busybox-1.35.0-x86_64-linux-musl/busybox
	if [[ ! -e $busybox ]]; then
		command -v curl > /dev/null || { echo "missing curl to fetch the pinned busybox" >&2; exit 2; }
		mkdir -p "$(dirname "$busybox")"
		curl -fsSL --proto =https -o "$busybox.part" "$pinned_url" ||
			{ rm -f "$busybox.part"; echo "cannot fetch the pinned busybox from $pinned_url" >&2; exit 1; }
		got=$(sha256sum < "$busybox.part" | cut -d' ' -f1)
		if [[ $got != "$pinned_sha256" ]]; then
			rm -f "$busybox.part"
			echo "$pinned_url: sha256 $got, and the pin is $pinned_sha256" >&2
			exit 1
		fi
		chmod 755 "$busybox.part"
		mv "$busybox.part" "$busybox"
	fi
	got=$(sha256sum < "$busybox" | cut -d' ' -f1)
	[[ $got == "$pinned_sha256" ]] ||
		{ echo "$busybox: sha256 $got, and the pin is $pinned_sha256: remove it to fetch it again" >&2; exit 1; }
	busybox_from="pinned $pinned_url"
fi
"$here/qemu-stock-host/check-busybox.sh" "$busybox" "${busybox_from}"
[[ -r $kernel ]] || { echo "cannot read --kernel $kernel" >&2; exit 2; }
if [[ -z $modules ]]; then
	release=$(file -bL "$kernel" | sed -n 's/.*version \([^ ]*\).*/\1/p')
	[[ -n $release ]] || { echo "$kernel: no release in it; give --modules" >&2; exit 2; }
	modules=/lib/modules/$release
fi
[[ -d $modules ]] || { echo "no modules directory $modules" >&2; exit 2; }
for tool in rustc zstd cpio gzip; do
	command -v "$tool" > /dev/null || { echo "missing $tool" >&2; exit 2; }
done

# Load order: each after what it depends on.
order=(mii usbnet cdc_ether cdc_ncm cdc-acm usbip-core vhci-hcd vsock vmw_vsock_virtio_transport_common vmw_vsock_virtio_transport)

mkdir -p "$out"
root=$(mktemp -d "${TMPDIR:-/tmp}/stock-host.XXXXXX")
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/bin" "$root/lib/modules" "$root/dev"
cp "$busybox" "$root/bin/busybox"
chmod 755 "$root/bin/busybox"
cp "$here/qemu-stock-host/init" "$root/init"
chmod 755 "$root/init"
# rustc is run from the repository, wherever this script is called from: with
# rustup, the directory picks the toolchain, so the helpers are always built
# by the repository's own (rust-toolchain.toml). That toolchain needs the
# x86_64-unknown-linux-musl target (`rustup target add`, run in the
# repository).
repo_rustc() { (cd "$here/.." && rustc "$@"); }
for helper in vhci-attach vsock-forward; do
	repo_rustc --edition 2021 -O --target x86_64-unknown-linux-musl -C panic=abort -C strip=symbols \
		--remap-path-prefix "$here/.."=/src \
		-o "$root/bin/$helper" "$here/qemu-stock-host/$helper.rs"
done
{
	echo "kernel $kernel sha256 $(sha256sum < "$kernel" | cut -d' ' -f1)"
	echo "busybox $busybox_from sha256 $(sha256sum < "$busybox" | cut -d' ' -f1)"
	for helper in vhci-attach vsock-forward; do
		echo "$helper from scripts/qemu-stock-host/$helper.rs sha256 $(sha256sum < "$here/qemu-stock-host/$helper.rs" | cut -d' ' -f1) ($(repo_rustc --version))"
	done
	echo "init scripts/qemu-stock-host/init sha256 $(sha256sum < "$here/qemu-stock-host/init" | cut -d' ' -f1)"
} > "$out/SOURCES"
for m in "${order[@]}"; do
	file=$(find "$modules/kernel" -name "$m.ko" -o -name "$m.ko.zst" -o -name "$m.ko.xz" -o -name "$m.ko.gz" | head -n1)
	[[ -n $file ]] || { echo "no module $m under $modules" >&2; exit 1; }
	case $file in
	*.zst) zstd -dq -c "$file" > "$root/lib/modules/$m.ko" ;;
	*.xz) xz -dc "$file" > "$root/lib/modules/$m.ko" ;;
	*.gz) gzip -dc "$file" > "$root/lib/modules/$m.ko" ;;
	*) cp "$file" "$root/lib/modules/$m.ko" ;;
	esac
	echo "module $file sha256 $(sha256sum < "$file" | cut -d' ' -f1)" >> "$out/SOURCES"
	echo "$m" >> "$root/lib/modules/order"
done
(cd "$root" && find . -mindepth 1 | LC_ALL=C sort | cpio --quiet -o -H newc -R 0:0 --reproducible) | gzip -9n > "$out/initramfs.cpio.gz"
cp "$kernel" "$out/kernel"
echo "stock host in $out:"
cat "$out/SOURCES"
