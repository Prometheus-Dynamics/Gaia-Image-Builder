#!/usr/bin/env bash
# shipped-paths-scan.sh BINARY: fails unless BINARY holds none of this
# machine's paths that a build can record: the cargo home, the toolchain's
# sysroot (its rust-src), $HOME, this checkout, the target directory and
# TMPDIR. Each is counted on its own line. Run it where the build ran, with
# its environment: the paths are the ones this machine has.
# scripts/shipped-flags.sh maps them out of a shipped build.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
bin=${1:?usage: shipped-paths-scan.sh BINARY}
[[ -f $bin ]] || { echo "shipped-paths-scan.sh: no file $bin" >&2; exit 2; }
declare -A paths=(
  ["cargo home"]=${CARGO_HOME:-$HOME/.cargo}
  ["toolchain sysroot"]=$(rustc --print sysroot)
  [home]=$HOME
  [checkout]=$PWD
  ["target directory"]=${CARGO_TARGET_DIR:-$PWD/target}
  [tmp]=${TMPDIR:-/tmp}
)
rc=0
for name in "cargo home" "toolchain sysroot" home checkout "target directory" tmp; do
  path=${paths[$name]}
  # The root, or a path too short to be told from ordinary text, is not
  # scanned for.
  if [[ ${#path} -lt 5 ]]; then
    echo "$name: $path: not scanned (too short)"
    continue
  fi
  n=$({ grep -a -o -F -- "$path" "$bin" || true; } | wc -l)
  echo "$name: $path: $n"
  [[ $n == 0 ]] || rc=1
done
[[ $rc == 0 ]] && echo "$bin holds none of this machine's paths" || echo "::error::$bin holds paths of this machine (counts above)"
exit "$rc"
