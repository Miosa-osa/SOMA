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

printf 'kernel build check contract passed\n'
