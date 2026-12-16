#!/usr/bin/env bash
# shipped-flags.sh: prints the CARGO_ENCODED_RUSTFLAGS a shipped (release)
# build of gaia runs with: the caller's own flags (CARGO_ENCODED_RUSTFLAGS,
# else RUSTFLAGS), then --remap-path-prefix from the cargo home to /cargo,
# and from the toolchain's rust-src to /rustc/<its commit>. Run it where the
# build runs: the rustc found there is the one asked.
#
# A build records the paths of its dependencies' sources, in the cargo home
# (panic locations survive strip): unmapped, a binary carried the builder's
# home, /home/<user>/.cargo/registry/src/... and .../git/checkouts/...,
# and two homes gave two binaries. The workspace's own crates are recorded
# relative to it already. scripts/shipped-paths-check.sh builds with two
# homes and compares. (cargo's trim-paths does this, but is not stable.)
#
# The standard library's files are recorded as /rustc/<commit>/library/...,
# but where the toolchain's rust-src component is installed rustc reads
# them from it and records that path instead: a release gaia built on such
# a machine held 33 paths of /home/<user>/.rustup/toolchains/<toolchain>/
# lib/rustlib/src/rust/library/... Mapped back to /rustc/<commit>, a build
# records the same path with rust-src or without.
#
# Encoded flags are split on 0x1f, not spaces, so a home with a space in it
# stays one flag.
set -euo pipefail
home=${CARGO_HOME:-$HOME/.cargo}
sysroot=$(rustc --print sysroot)
commit=$(rustc -vV | sed -n 's/^commit-hash: //p')
[[ $commit =~ ^[0-9a-f]{40}$ ]] || { echo "shipped-flags.sh: rustc names no commit hash (rustc -vV)" >&2; exit 2; }
remap="--remap-path-prefix=$home=/cargo"$'\037'"--remap-path-prefix=$sysroot/lib/rustlib/src/rust=/rustc/$commit"
if [[ -n ${CARGO_ENCODED_RUSTFLAGS:-} ]]; then
  printf '%s\037%s' "$CARGO_ENCODED_RUSTFLAGS" "$remap"
elif [[ -n ${RUSTFLAGS:-} ]]; then
  read -r -a words <<< "$RUSTFLAGS"
  (IFS=$'\037' && printf '%s\037%s' "${words[*]}" "$remap")
else
  printf '%s' "$remap"
fi
