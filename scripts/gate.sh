#!/usr/bin/env bash
# The check every PR into dev must pass. CI runs exactly this.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# One niceness for all heavy work on the host (see the script).
source scripts/nice.sh
# Incremental compilation on a kept target (here: an edit to gaia-store, the
# workspace's test binaries rebuilt, interleaved 3 and 3 at load 120-149:
# 127 CPU-s and 20.1 s against 219 CPU-s and 27.6 s). Off on CI, which
# builds from nothing, where it only writes more.
if [ -n "${GITHUB_ACTIONS:-}" ]; then
  export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}"
else
  export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-1}"
fi

# The commit gate-built binaries carry in `gaia --version`: plainly not a
# commit. The real HEAD (with -dirty) differs with every commit and edit,
# and as a string in the binary it moves the loaded code of every case that
# runs gaia, so those cases ran again whatever changed (gaia-verdict keys on
# that code). Builds outside the gate embed the real HEAD (build.rs).
export GAIA_COMMIT=gate

# One target directory, one worktree: refused before cargo runs (see the
# script for why).
scripts/gate-target.sh

# With GAIA_GATE_CARGO_HOME naming a cargo home of the gate's own, it is
# filled from the committed lock files first (the only step online), then
# every lane runs offline in it: none downloads, and none waits on another
# program's lock on ~/.cargo's package cache. Unset (CI, developers), cargo
# keeps the caller's CARGO_HOME. The name is not passed on: a gate the
# cases run (tests/all/gate_steps.rs) fetches nothing.
if [ -n "${GAIA_GATE_CARGO_HOME:-}" ]; then
  scripts/gate-home.sh "$GAIA_GATE_CARGO_HOME"
  export CARGO_HOME="$GAIA_GATE_CARGO_HOME" CARGO_NET_OFFLINE=true
fi
unset GAIA_GATE_CARGO_HOME

step() {
  local label="$1" start rc=0
  shift
  echo "==> $label"
  start=$SECONDS
  "$@" || rc=$?
  if [ "$rc" -ne 0 ]; then
    echo "gate failed: step '$label', exit $rc" >&2
    exit "$rc"
  fi
  echo "    $label: $((SECONDS - start)) s"
}

# What the tests have to cover (scripts/gate-lanes.py): nothing when this
# code tree passed already, the packages a change can reach when a passed
# ancestor is known, else everything. GAIA_GATE_FULL=1 runs everything.
# What this gate tests: HEAD and whether the worktree is clean, now. The
# pass is recorded for that commit only if nothing moved by the end.
gate_start=$(scripts/gate-lanes.py start)
plan="full asked for by GAIA_GATE_FULL=1"
if [ "${GAIA_GATE_FULL:-}" != 1 ]; then
  plan=$(scripts/gate-lanes.py plan)
fi
echo "==> plan: $plan"
case "$plan" in
  none\ *)
    echo "gate passed (this code tree passed at ${plan#none }; nothing it tests changed)"
    exit 0
    ;;
  lanes\ *)
    read -r -a lane_words <<< "${plan#lanes }"
    packages=() doc_packages=()
    for word in "${lane_words[@]:1}"; do
      packages+=(-p "${word%:bin}")
      [[ $word == *:bin ]] || doc_packages+=(-p "$word")
    done
    ;;
  *) packages=(--workspace) doc_packages=(--workspace) ;;
esac

# The workspace glob matches nothing until the first crate lands.
# The committed Cargo.lock is what is built and tested. A manifest change
# without its lock change stops here.
lock() {
  if ! cargo metadata --locked --format-version 1 > /dev/null; then
    echo "Cargo.lock does not match the manifests." >&2
    echo "Run: cargo metadata --format-version 1 > /dev/null   (it updates only what the manifests changed)" >&2
    echo "Then commit Cargo.lock with your change." >&2
    return 1
  fi
}

# Without nextest the gate fails, saying so, unless GAIA_GATE_UNBOUNDED=1:
# cargo test would run the same cases with no bound on any of them. Then the
# steps run one after another.
unbounded_tests() {
  if [ "${GAIA_GATE_UNBOUNDED:-}" = 1 ]; then
    # Asked for by name: without nextest a process is a whole test binary,
    # so no case has a bound and a hung one holds this run.
    echo "cargo-nextest is not installed, and GAIA_GATE_UNBOUNDED=1: the tests run under plain cargo test, WITH NO BOUND on any test" >&2
    cargo test --locked "${packages[@]}" --all-features
  else
    echo "cargo-nextest is not installed: the gate's tests run under it, each case bounded (scripts/test-bound.py)." >&2
    echo "Install it (cargo install cargo-nextest --locked), or set GAIA_GATE_UNBOUNDED=1 to run the tests with no bound on any of them." >&2
    return 1
  fi
}

# `gaia store verify` on a small store this step makes in its own temp
# directory: two file objects, each named by its sha256 as the store lays
# them out. It must exit 0. Then one object is rewritten, and it must exit 2,
# so the check is not passing by accident. The gate never walks a real store.
store_verify() {
  cargo build --locked -q -p gaia
  local gaia="${CARGO_TARGET_DIR:-target}/debug/gaia" dir first h rc
  dir=$(mktemp -d "${TMPDIR:-/tmp}/gate-store-verify.XXXXXX")
  for text in alpha beta; do
    printf '%s\n' "$text" > "$dir/tmp"
    h=$(sha256sum "$dir/tmp" | cut -d' ' -f1)
    mkdir -p "$dir/store/objects/file/${h:0:2}"
    mv "$dir/tmp" "$dir/store/objects/file/${h:0:2}/$h"
    first=${first:-$dir/store/objects/file/${h:0:2}/$h}
  done
  # No RETURN trap: it would fire again when the caller returns, with no
  # `dir`. The directory is removed on each way out.
  rc=0
  "$gaia" store verify --store "$dir/store" || rc=$?
  if [ "$rc" != 0 ]; then
    rm -rf -- "$dir"
    echo "store verify: a store whose objects match must exit 0, exited $rc" >&2
    return 1
  fi
  printf 'gamma\n' > "$first"
  rc=0
  "$gaia" store verify --store "$dir/store" > /dev/null || rc=$?
  rm -rf -- "$dir"
  if [ "$rc" != 2 ]; then
    echo "store verify: an object that does not match must exit 2, exited $rc" >&2
    return 1
  fi
}

# One after another, as on a CI runner: the cases under cargo-nextest, then
# the doc tests; both run and both statuses count.
serial_tests() {
  local cases_rc=0 docs_rc=0
  cases || cases_rc=$?
  if [ "${#doc_packages[@]}" -gt 0 ]; then
    cargo test --locked "${doc_packages[@]}" --all-features --doc || docs_rc=$?
  fi
  if [ "$cases_rc" -ne 0 ] || [ "$docs_rc" -ne 0 ]; then
    echo "tests failed: nextest exit $cases_rc, doc tests exit $docs_rc" >&2
    return 1
  fi
}

# Locally, the steps after `lock` run side by side, as three lines of work:
#   format, which takes no cargo lock;
#   the test build, then the cases under cargo-nextest (each case its own
#   process);
#   clippy, then the doc tests (which nextest does not run), then the store
#   check: started once nextest's own cargo is done and its cases run.
# cargo takes one lock per target directory, so its commands still go one
# at a time; what overlaps is the case run and format with them. Measured at
# load 104-128 on a gaia-store edit, 3 alternated pairs: 107.3/69.8/59.3 s
# one after another, 65.8/56.8/42.5 s side by side, at the same CPU-s. On a
# CI runner (4 vCPUs) the steps run one after another: there side by side
# gained nothing (an emulated runner, 4 CPUs: 234/278 s side by side, 260/261
# s one after another), and clippy beside the first cases left a timing case
# decided by when that load arrived.
#
# Each step writes its output to a log of its own and its exit status to a
# file; the gate waits for every PID it started and reads every status
# itself (errexit does not see a background job's). The logs are printed in
# step order, and each failed step is named with its exit status. Locally
# the first failure stops the other lines of work: each runs in a process
# group of its own, and the gate signals those groups by the PIDs it
# recorded. On a CI runner every step runs to its end, so one red run
# names every step that fails there.
logs=""
on_ci() { [ -n "${GITHUB_ACTIONS:-}" ]; }

# run_step LABEL COMMAND...: COMMAND's output to LABEL's log, its exit status
# to LABEL's status file; returns that status.
run_step() {
  local label="$1" start rc=0
  shift
  start=$SECONDS
  {
    echo "==> $label"
    "$@" || rc=$?
    if [ "$rc" -eq 0 ]; then
      echo "    $label: $((SECONDS - start)) s"
    else
      echo "    $label: failed, exit $rc, after $((SECONDS - start)) s"
    fi
  } > "$logs/$label.log" 2>&1
  echo "$rc" > "$logs/$label.status"
  return "$rc"
}

# Each case runs through scripts/test-bound.py (cargo's runner for the host's
# own target): a case that hangs is stopped at its bound and fails by name,
# and the bound counts the time the case could use, not the time it waited
# for a CPU on a busy machine (see the script). On a CI runner every case
# runs to its end.
cases() {
  local host runner all=()
  host=$(rustc -vV | sed -n 's/^host: //p')
  runner="CARGO_TARGET_$(printf '%s' "$host" | tr 'a-z-' 'A-Z_')_RUNNER"
  if on_ci; then all=(--no-fail-fast); fi
  env "$runner=$PWD/scripts/test-bound.py" \
    cargo nextest run --locked "${packages[@]}" "${all[@]}" --all-features
}

doc_tests() {
  if [ "${#doc_packages[@]}" -gt 0 ]; then
    cargo test --locked "${doc_packages[@]}" --all-features --doc
  else
    echo "no library in the plan: no doc tests"
  fi
}

# The test build, then the cases: the same packages and features as the
# case run, so nextest's own cargo finds everything built.
test_line() {
  run_step "test build" cargo test --no-run --locked "${packages[@]}" --all-features || return
  run_step tests cases
}

# clippy, the doc tests and the store check, once the case run has begun
# (or ended, or its line stopped before it). Locally the line stops at its
# first failure; on CI each step runs.
cases_begun() {
  grep -qE 'Starting [0-9]+ tests' "$logs/tests.log" 2> /dev/null && return 0
  [ -e "$logs/tests.status" ] && return 0
  [ -e "$logs/test build.status" ] && [ "$(cat "$logs/test build.status")" != 0 ]
}

check_line() {
  local rc=0
  until cases_begun; do
    sleep 0.2
  done
  run_step clippy cargo clippy --locked --workspace --all-targets --all-features -- -D warnings || { rc=1; on_ci || return 1; }
  run_step "doc tests" doc_tests || { rc=1; on_ci || return 1; }
  run_step "store verify" store_verify || rc=1
  return "$rc"
}

# The lines of work by PID; signalled as groups if the gate is stopped.
declare -A line=()
stop_lines() {
  local pid
  for pid in "${!line[@]}"; do
    kill -TERM -- "-$pid" 2> /dev/null || true
  done
}

side_by_side() {
  local pid rc failed=0 label
  logs=$(mktemp -d "${TMPDIR:-/tmp}/gate-steps.XXXXXX")
  trap 'stop_lines; exit 130' INT TERM
  set -m
  run_step format cargo fmt --all --check &
  line[$!]=format
  test_line &
  line[$!]="test line"
  check_line &
  line[$!]="check line"
  set +m
  while [ "${#line[@]}" -gt 0 ]; do
    rc=0
    wait -n -p pid "${!line[@]}" || rc=$?
    [ -n "${pid:-}" ] || break
    unset "line[$pid]"
    if [ "$rc" -ne 0 ] && [ "$failed" -eq 0 ]; then
      failed=1
      on_ci || stop_lines
    fi
  done
  trap - INT TERM
  for label in format "test build" tests clippy "doc tests" "store verify"; do
    if [ -e "$logs/$label.log" ]; then
      cat "$logs/$label.log"
    fi
  done
  for label in format "test build" tests clippy "doc tests" "store verify"; do
    if [ -e "$logs/$label.status" ] && [ "$(cat "$logs/$label.status")" != 0 ]; then
      echo "gate failed: step '$label', exit $(cat "$logs/$label.status") (its log is above)" >&2
      failed=1
    elif [ ! -e "$logs/$label.status" ] && [ -e "$logs/$label.log" ]; then
      echo "gate failed: step '$label' was stopped before it ended, after another step failed" >&2
      failed=1
    elif [ ! -e "$logs/$label.status" ]; then
      # Every step must have run and passed: one that never ran is red,
      # never absent.
      echo "gate failed: step '$label' did not run" >&2
      failed=1
    fi
  done
  rm -rf -- "$logs"
  return "$failed"
}

if compgen -G "crates/*/*/Cargo.toml" > /dev/null; then
  step lock lock
  if cargo nextest --version > /dev/null 2>&1 && ! on_ci; then
    side_by_side
  elif cargo nextest --version > /dev/null 2>&1; then
    step format cargo fmt --all --check
    step clippy cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
    step tests serial_tests
    step "store verify" store_verify
  else
    step format cargo fmt --all --check
    step clippy cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
    step tests unbounded_tests
    if [ "${#doc_packages[@]}" -gt 0 ]; then
      step "doc tests" cargo test --locked "${doc_packages[@]}" --all-features --doc
    fi
    step "store verify" store_verify
  fi
else
  echo "no crates yet"
fi

# The builder stays general: nothing in Gaia's code, recipes or helper
# scripts is built for one named product. Names in code are fine where they
# are what makes the thing work (a SoC's image format, a flash tool's chip);
# what is held out of these layers is the products' own names, listed in
# scripts/product-names (scripts/check.sh reads the same file). A product's
# facts live in its descriptions and in examples/.
if compgen -G "crates/*/*/src" > /dev/null; then
  step "no product names in code" bash -c '
    targets=(crates/*/*/src)
    [ -d recipes ] && targets+=(recipes)
    for s in scripts/*.sh; do [ -f "$s" ] && targets+=("$s"); done
    ! grep -rn -i -E -f scripts/product-names "${targets[@]}"
  '
fi

if [ -x scripts/check-boundaries.sh ]; then
  step boundaries scripts/check-boundaries.sh
fi

# shellcheck disable=SC2086 # two words: the HEAD and clean|dirty
scripts/gate-lanes.py passed $gate_start
echo "gate passed"
