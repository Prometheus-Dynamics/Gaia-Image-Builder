#!/usr/bin/env bash
# Repeatable release-mode hot-path benchmarks for Gaia.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Provide a deterministic 32-byte Ed25519 seed in a 0600 temp file so the
# signed flash-image benchmark runs without needing unsafe set_var in Rust.
key_dir=$(mktemp -d)
trap 'rm -rf -- "$key_dir"' EXIT
key_file="$key_dir/bench.key"
printf '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n' > "$key_file"
chmod 0600 "$key_file"

GAIA_BENCH_FLASH_KEY="$key_file" \
  cargo test --release --locked -p gaia --test all "${1:-perf_}" -- --ignored --nocapture --test-threads=1
