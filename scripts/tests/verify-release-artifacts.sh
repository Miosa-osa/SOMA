#!/usr/bin/env bash

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
readonly SCRIPT_DIR
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd -P)"
readonly REPO_ROOT
readonly VERIFIER="${REPO_ROOT}/scripts/verify-release-artifacts.sh"

cd "$REPO_ROOT"

fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

require_command() {
    if ! command -v "$1" >/dev/null 2>&1; then
        fail "required command not found: $1"
    fi
}

write_binary_manifest() {
    local directory="$1"
    local manifest_name="$2"
    shift 2
    local digest file

    : > "$directory/$manifest_name"
    for file in "$@"; do
        digest="$(sha256_digest "$directory/$file")"
        printf '%s *%s\n' "$digest" "$file" >> "$directory/$manifest_name"
    done
}

sha256_digest() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum -- "$1" | awk '{ print $1 }'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 -- "$1" | awk '{ print $1 }'
    else
        fail 'sha256sum or shasum is required'
    fi
}

require_command cmp
require_command grep
require_command jq
require_command tar

test_root="$(mktemp -d "${TMPDIR:-/tmp}/soma-verifier-test.XXXXXX")"
cleanup() {
    find "$test_root" -depth -delete
}
trap cleanup EXIT

release_tag="v0.0.0-test"
release_target="x86_64-pc-windows-msvc"
cli_binary="soma.exe"
mcp_binary="soma-mcp.exe"
bundle_name="soma-${release_tag}-${release_target}"
archive_name="${bundle_name}.tar.gz"
stage_dir="$test_root/stage"
bundle_dir="$stage_dir/$bundle_name"
delivery_dir="$test_root/delivery"
bad_delivery_dir="$test_root/bad-delivery"
mkdir -p "$bundle_dir" "$delivery_dir" "$bad_delivery_dir"

cp LICENSE NOTICE "$bundle_dir/"
{
    printf 'release_tag=%s\n' "$release_tag"
    printf 'target=%s\n' "$release_target"
    printf 'revision=test-fixture\n'
} > "$bundle_dir/BUILD-INFO.txt"
printf 'test CLI binary\n' > "$bundle_dir/$cli_binary"
printf 'test MCP binary\n' > "$bundle_dir/$mcp_binary"
chmod 0755 "$bundle_dir/$cli_binary" "$bundle_dir/$mcp_binary"

write_binary_manifest "$bundle_dir" SHA256SUMS \
    BUILD-INFO.txt LICENSE NOTICE "$cli_binary" "$mcp_binary"
tar -czf "$delivery_dir/$archive_name" -C "$stage_dir" "$bundle_name"
records_name="${bundle_name}.binaries.json"
for binary in "$cli_binary" "$mcp_binary"; do
    jq -n --arg name "$binary" --arg archive "$archive_name" --arg path "$bundle_name/$binary" \
        --arg sha256 "$(sha256_digest "$bundle_dir/$binary")" \
        --argjson size "$(wc -c < "$bundle_dir/$binary" | tr -d ' ')" \
        --arg release "${release_tag#v}" \
        '{name: $name, archive: $archive, path: $path, sha256: $sha256, size: $size,
          release: $release, commit: ("a" * 40), reports_commit: true, source: "clean",
          profile: "release", target: "x86_64-pc-windows-msvc", api_version: null,
          protocols: {}}'
done | jq -s . > "$delivery_dir/$records_name"
write_binary_manifest "$delivery_dir" SHA256SUMS "$archive_name" "$records_name"

grep -Eq '^[0-9a-f]{64} \*' "$bundle_dir/SHA256SUMS" ||
    fail 'inner fixture manifest does not contain binary-mode checksum markers'
grep -Eq '^[0-9a-f]{64} \*' "$delivery_dir/SHA256SUMS" ||
    fail 'outer fixture manifest does not contain binary-mode checksum markers'
cp "$bundle_dir/SHA256SUMS" "$test_root/inner-before"
cp "$delivery_dir/SHA256SUMS" "$test_root/outer-before"

"$VERIFIER" client \
    "$delivery_dir" "$release_tag" "$release_target" "$cli_binary" "$mcp_binary"

cmp -s "$test_root/inner-before" "$bundle_dir/SHA256SUMS" ||
    fail 'inner checksum manifest changed during verification'
cmp -s "$test_root/outer-before" "$delivery_dir/SHA256SUMS" ||
    fail 'outer checksum manifest changed during verification'

cp "$delivery_dir/$archive_name" "$delivery_dir/$records_name" "$bad_delivery_dir/"
archive_digest="$(sha256_digest "$bad_delivery_dir/$archive_name")"
records_digest="$(sha256_digest "$bad_delivery_dir/$records_name")"
{
    printf '%s **%s\n' "$archive_digest" "$archive_name"
    printf '%s *%s\n' "$records_digest" "$records_name"
} > "$bad_delivery_dir/SHA256SUMS"
if "$VERIFIER" client \
    "$bad_delivery_dir" "$release_tag" "$release_target" "$cli_binary" "$mcp_binary" \
    > "$test_root/bad-verifier.log" 2>&1; then
    fail 'verifier removed more than one leading binary-mode marker'
fi
grep -Fq 'checksum manifest does not cover exactly the shipped files' \
    "$test_root/bad-verifier.log" ||
    fail 'verifier rejected the double marker for an unexpected reason'

# A record that does not match its binary is refused.
lying_dir="$test_root/lying-delivery"
mkdir -p "$lying_dir"
cp "$delivery_dir/$archive_name" "$lying_dir/"
jq '.[0].sha256 = ("0" * 64)' "$delivery_dir/$records_name" > "$lying_dir/$records_name"
write_binary_manifest "$lying_dir" SHA256SUMS "$archive_name" "$records_name"
if "$VERIFIER" client \
    "$lying_dir" "$release_tag" "$release_target" "$cli_binary" "$mcp_binary" \
    > "$test_root/lying-verifier.log" 2>&1; then
    fail 'verifier accepted a binary record whose digest is wrong'
fi
grep -Fq 'does not match the binary' "$test_root/lying-verifier.log" ||
    fail 'verifier rejected the wrong digest for an unexpected reason'

# A host bundle whose soma-vmm needs a loader is refused: the jail root it starts in has none.
host_target="x86_64-unknown-linux-gnu"
host_bundle="soma-host-${release_tag}-${host_target}"
host_delivery="$test_root/host-delivery"
mkdir -p "$stage_dir/$host_bundle" "$host_delivery"
cp LICENSE NOTICE "$stage_dir/$host_bundle/"
printf 'release_tag=%s\ntarget=%s\n' "$release_tag" "$host_target" \
    > "$stage_dir/$host_bundle/BUILD-INFO.txt"
cp "$(type -P true)" "$stage_dir/$host_bundle/soma-vmm"
chmod 0755 "$stage_dir/$host_bundle/soma-vmm"
write_binary_manifest "$stage_dir/$host_bundle" SHA256SUMS BUILD-INFO.txt LICENSE NOTICE soma-vmm
tar -czf "$host_delivery/$host_bundle.tar.gz" -C "$stage_dir" "$host_bundle"
jq --arg archive "$host_bundle.tar.gz" --arg path "$host_bundle/soma-vmm" --arg target "$host_target" \
    --arg sha256 "$(sha256_digest "$stage_dir/$host_bundle/soma-vmm")" \
    --argjson size "$(wc -c < "$stage_dir/$host_bundle/soma-vmm" | tr -d ' ')" \
    '[.[0] + {name: "soma-vmm", archive: $archive, path: $path, target: $target,
              sha256: $sha256, size: $size}]' \
    "$delivery_dir/$records_name" > "$host_delivery/$host_bundle.binaries.json"
write_binary_manifest "$host_delivery" SHA256SUMS "$host_bundle.tar.gz" "$host_bundle.binaries.json"
if "$VERIFIER" bundle "$host_delivery" "$release_tag" "$host_target" host soma-vmm \
    > "$test_root/host-verifier.log" 2>&1; then
    fail 'verifier accepted a host bundle whose soma-vmm is dynamically linked'
fi
grep -Fq 'not statically linked' "$test_root/host-verifier.log" ||
    fail "verifier rejected the dynamic soma-vmm for an unexpected reason: $(cat "$test_root/host-verifier.log")"


# A host bundle that ships no soma-vmm at all is refused rather than passed with nothing checked.
# Its bytes are the client bundle the first case accepted, so the kind is all that differs.
bare_bundle="soma-host-${release_tag}-${release_target}"
bare_delivery="$test_root/bare-delivery"
mkdir -p "$bare_delivery"
cp -R "$bundle_dir" "$stage_dir/$bare_bundle"
tar -czf "$bare_delivery/$bare_bundle.tar.gz" -C "$stage_dir" "$bare_bundle"
jq --arg archive "$bare_bundle.tar.gz" --arg bundle "$bare_bundle" \
    'map(.archive = $archive | .path = ($bundle + "/" + .name))' \
    "$delivery_dir/$records_name" > "$bare_delivery/$bare_bundle.binaries.json"
write_binary_manifest "$bare_delivery" SHA256SUMS "$bare_bundle.tar.gz" "$bare_bundle.binaries.json"
if "$VERIFIER" bundle "$bare_delivery" "$release_tag" "$release_target" host \
    "$cli_binary" "$mcp_binary" > "$test_root/bare-verifier.log" 2>&1; then
    fail 'verifier accepted a host bundle that ships no soma-vmm'
fi
grep -Fq 'holds no soma-vmm' "$test_root/bare-verifier.log" ||
    fail "verifier rejected the bundle without soma-vmm for an unexpected reason: $(cat "$test_root/bare-verifier.log")"

printf 'release artifact verifier regression tests passed\n'
