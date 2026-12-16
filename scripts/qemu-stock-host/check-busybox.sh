#!/usr/bin/env bash
# Checks that FILE is a busybox the stock host's init can run: it answers as
# `busybox` (the multi-call applet: the init is `#!/bin/busybox sh`), it has
# `--install`, and it has every applet in scripts/qemu-stock-host/applets.
# Says what is missing and exits 1 otherwise. FILE runs on this machine (a
# static x86_64 busybox), only with --list and --help.
#
#   scripts/qemu-stock-host/check-busybox.sh FILE [WHAT]
#
# WHAT names FILE in the messages (default: FILE).
set -euo pipefail

file=${1:?usage: check-busybox.sh FILE [WHAT]}
what=${2:-$file}
here=$(cd "$(dirname "$0")" && pwd)
sum=$(sha256sum < "$file" | cut -d' ' -f1)
fail() {
	echo "stock host busybox $what (sha256 $sum): $1" >&2
	echo "  scripts/qemu-stock-host.sh without --busybox uses the pinned one (see its --help)" >&2
	exit 1
}
[[ -x $file ]] || fail "not executable"
# A busybox picks its applet by the name it is run as: run it as `busybox`.
if ! list=$( (exec -a busybox "$file" --list) 2>&1); then
	fail "it does not answer as busybox (\`busybox --list\` said: ${list//$'\n'/ }); the init runs /bin/busybox sh"
fi
help=$( (exec -a busybox "$file" --help) 2>&1 || true)
[[ $help == *"--install"* ]] || fail "it has no --install, which the init runs"
missing=()
while read -r applet; do
	[[ -z $applet || $applet == \#* ]] && continue
	grep -qxF -- "$applet" <<< "$list" || missing+=("$applet")
done < "$here/applets"
[[ ${#missing[@]} -eq 0 ]] || fail "no applet ${missing[*]}, which the init runs"
