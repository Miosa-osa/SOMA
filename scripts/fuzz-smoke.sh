#!/usr/bin/env bash
#
# Builds every fuzz target and runs each one for a bounded time.
#
#   scripts/fuzz-smoke.sh [SECONDS_PER_TARGET]      (default 30)
#
# The targets are built with the pinned stable toolchain and no sanitizer. The parsers they drive
# are safe Rust, so what a run looks for is a panic, an arithmetic overflow, or a failed assertion,
# and cargo-fuzz enables debug assertions and overflow checks. A longer campaign under an address
# sanitizer needs a nightly toolchain and is run by hand with `cargo +nightly fuzz run`.
#
# It needs cargo-fuzz 0.13.2: cargo install --locked --version 0.13.2 cargo-fuzz

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
readonly REPO_ROOT
cd "$REPO_ROOT"

seconds="${1:-30}"
[[ "$seconds" =~ ^[1-9][0-9]*$ ]] || { printf 'usage: fuzz-smoke.sh [SECONDS_PER_TARGET]\n' >&2; exit 2; }
command -v cargo-fuzz >/dev/null 2>&1 ||
    { printf 'required command not found: cargo-fuzz (see the head of this script)\n' >&2; exit 1; }

# cargo-fuzz passes no --locked, so the lock is checked before it can be rewritten.
cargo metadata --locked --format-version 1 --manifest-path fuzz/Cargo.toml >/dev/null

targets="$(cargo fuzz list)"
[[ -n "$targets" ]] || { printf 'fuzz/ declares no target\n' >&2; exit 1; }
cargo fuzz build --sanitizer none

failed=0
while IFS= read -r target; do
    printf '\n==> fuzzing %s for %s seconds\n' "$target" "$seconds"
    if ! cargo fuzz run --sanitizer none "$target" -- \
        "-max_total_time=${seconds}" -timeout=10 -max_len=16384 </dev/null; then
        printf '%s failed; the input is under fuzz/artifacts/%s\n' "$target" "$target" >&2
        failed=1
    fi
done <<< "$targets"
exit "$failed"
