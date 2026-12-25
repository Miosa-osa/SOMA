#!/usr/bin/env bash
#
# Proves kernel/check-build.py calls a built kernel stale whenever an input of the build moved.
# build-soma.sh skips the kernel build on its word, so a wrong yes ships a kernel that is not the
# one the checkout describes. No kernel is compiled: the manifest is the one build.sh would write.

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf -- "$WORK"' EXIT

fresh() {
    rm -rf -- "$WORK/kernel"
    mkdir -p "$WORK/kernel/out"
    cp "$TEST_REPO_ROOT"/kernel/{source.json,config-x86_64-soma-v1,required-config.txt,Dockerfile} \
        "$WORK/kernel/"
    python3 - "$WORK/kernel" <<'PY'
import hashlib, json, pathlib, sys
kernel = pathlib.Path(sys.argv[1])
source = json.loads((kernel / "source.json").read_text())
sha = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
output = kernel / "out" / f"vmlinux-{source['kernel_version']}-soma-v1"
output.write_bytes(b"kernel")
(kernel / "out" / "manifest.json").write_text(json.dumps({
    "kernel_version": source["kernel_version"],
    "source": {"tarball_sha256": source["tarball_sha256"]},
    "config": {"sha256": sha(kernel / source["config"]),
               "required_sha256": sha(kernel / "required-config.txt")},
    "builder": {"base_image": source["builder_base_image"], "toolchain": source["toolchain"],
                "dockerfile_sha256": sha(kernel / "Dockerfile")},
    "build": {"env": source["reproducible_env"]},
    "output": {"sha256": sha(output)},
}))
PY
}

expect_stale() {
    local reason="$1" said status=0
    said="$(python3 "$TEST_REPO_ROOT/kernel/check-build.py" "$WORK/kernel")" || status=$?
    [[ "$status" -eq 1 && "$said" == *"$reason"* ]] || {
        printf 'expected a rebuild because of %s, got status %s: %s\n' "$reason" "$status" "$said" >&2
        exit 1
    }
}

fresh
python3 "$TEST_REPO_ROOT/kernel/check-build.py" "$WORK/kernel"

for input in config-x86_64-soma-v1 required-config.txt Dockerfile; do
    fresh
    printf '# changed\n' >>"$WORK/kernel/$input"
    expect_stale "$input"
done
fresh
sed -i.bak 's/"tarball_sha256": "./"tarball_sha256": "0/' "$WORK/kernel/source.json"
expect_stale 'source tarball'
fresh
for kernel in "$WORK"/kernel/out/vmlinux-*; do printf 'other' >"$kernel"; done
expect_stale 'built kernel'
fresh
rm "$WORK/kernel/out/manifest.json"
expect_stale 'manifest.json'

# An image of an older version may lie beside the built one, and is not the one a Generation gets.
fresh
version="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["kernel_version"])' \
    "$WORK/kernel/source.json")"
printf 'older' >"$WORK/kernel/out/vmlinux-0.0.1-soma-v1"
mkdir -p "$WORK/scripts" "$WORK/tools/erofs" "$WORK/tools/e2fsprogs"
mkdir -p "$WORK/target/x86_64-unknown-linux-musl/release" "$WORK/target/release/examples"
: >"$WORK/target/x86_64-unknown-linux-musl/release/soma-guest-agent"
printf '#!/bin/sh\n' >"$WORK/target/release/examples/prepare_generation"
chmod +x "$WORK/target/release/examples/prepare_generation"
cp "$TEST_REPO_ROOT/kernel/check-build.py" "$WORK/kernel/"
cp "$TEST_REPO_ROOT/scripts/prepare-generation.sh" "$WORK/scripts/"
chosen_kernel() {
    # shellcheck disable=SC2016 # expanded by the shell that sources the script
    bash -c 'source "$1"; FS_TOOLS="$2"; resolve_inputs; printf "%s\n" "$KERNEL"' _ \
        "$WORK/scripts/prepare-generation.sh" "$WORK/tools" 2>&1
}
chosen="$(chosen_kernel)"
[[ "$chosen" == */kernel/out/"vmlinux-$version-soma-v1" ]] || {
    printf 'the kernel of a Generation is %s, not the built version %s\n' "$chosen" "$version" >&2
    exit 1
}
rm "$WORK/kernel/out/vmlinux-$version-soma-v1"
if chosen="$(chosen_kernel)"; then
    printf 'an older kernel was taken for one that is not built: %s\n' "$chosen" >&2
    exit 1
fi
[[ "$chosen" == *"no built kernel "*"vmlinux-$version-soma-v1"* ]] || {
    printf 'the refusal does not name the kernel that is missing: %s\n' "$chosen" >&2
    exit 1
}

# The same holds for a variant, whose image build-variant.sh leaves in a directory of its own.
mkdir "$WORK/kernel/out-desktop"
for older in 0.0.1 "$version"; do
    printf '%s' "$older" >"$WORK/kernel/out-desktop/vmlinux-$older-soma-desktop"
done
chosen="$(python3 "$TEST_REPO_ROOT/kernel/check-build.py" --image --variant desktop "$WORK/kernel")"
[[ "$(cat "$chosen")" == "$version" ]] || {
    printf 'the desktop kernel is %s, not the version source.json names\n' "$chosen" >&2
    exit 1
}

printf 'kernel build check contract passed\n'
