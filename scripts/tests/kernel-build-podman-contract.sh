#!/usr/bin/env bash
#
# Proves every kernel build keeps the caller's own id in its container when rootless Podman answers
# as the docker CLI, where the builder cannot read the repository otherwise, and that real Docker,
# which refuses the flag, is never given it. No kernel is compiled: the container CLI is a stand-in
# that records how it was asked to run the builder.

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf -- "$WORK"' EXIT

mkdir -p "$WORK/bin" "$WORK/kernel/out/src"
cp "$TEST_REPO_ROOT"/kernel/{build.sh,build-variant.sh,source.json,Dockerfile} "$WORK/kernel/"
# A source that is already there with the digest source.json states, so nothing is downloaded.
python3 - "$WORK/kernel" <<'PY'
import hashlib, json, pathlib, sys
kernel = pathlib.Path(sys.argv[1])
source = json.loads((kernel / "source.json").read_text())
source["tarball_sha256"] = hashlib.sha256(b"source").hexdigest()
(kernel / "source.json").write_text(json.dumps(source))
(kernel / "out/src" / f"linux-{source['kernel_version']}.tar.xz").write_bytes(b"source")
PY
cat >"$WORK/bin/docker" <<'SH'
#!/bin/sh
case "$1" in
    --version) printf '%s\n' "$CONTAINER_CLI" ;;
    build) printf 'sha256:builder\n' ;;
    run) printf '%s\n' "$@" >"$RECORD" ;;
esac
SH
chmod +x "$WORK/bin/docker"

expect_userns() {
    local cli="$1" wanted="$2" given
    shift 2
    rm -f -- "$WORK/run"
    PATH="$WORK/bin:$PATH" CONTAINER_CLI="$cli" RECORD="$WORK/run" \
        "$WORK/kernel/$1" "${@:2}" >/dev/null
    given="$(grep -c -x -e '--userns=keep-id' "$WORK/run" || true)"
    [[ "$given" -eq "$wanted" ]] || {
        printf '%s under %s was given --userns=keep-id %s times, not %s\n' \
            "$*" "$cli" "$given" "$wanted" >&2
        exit 1
    }
}

for build in 'build.sh' 'build-variant.sh large' 'build-variant.sh desktop'; do
    read -r -a command <<<"$build"
    expect_userns 'podman version 5.4.2' 1 "${command[@]}" regen-config
    expect_userns 'Docker version 29.1.3, build 29.1.3' 0 "${command[@]}" regen-config
done

printf 'kernel build Podman contract passed\n'
