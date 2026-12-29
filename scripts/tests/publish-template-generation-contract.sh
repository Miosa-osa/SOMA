#!/usr/bin/env bash
#
# Proves that publishing a template removes what a killed run left behind, and only that, and that
# it builds nothing where its image would be booted without the host's jail.
#
# The release tools are stand-ins; the staging, its locks and its cleanup are the script's own.

set -euo pipefail

if ! command -v flock >/dev/null 2>&1; then
    printf 'skipped: publishing a template needs flock, which this host does not have\n'
    exit 0
fi

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly PUBLISH="$TEST_REPO_ROOT/scripts/publish-template-generation.sh"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf -- "$WORK"' EXIT

DIGEST="$(printf 'a%.0s' {1..64})"
readonly REFERENCE="registry.example/agent@sha256:$DIGEST"
readonly INCOMING="$WORK/root/.incoming"
mkdir -p "$WORK/release" "$WORK/inputs"
mkdir -m 0700 "$WORK/root"
mkfifo "$WORK/started" "$WORK/go"

# What the compiler does in this run: finish, wait for the test, or take the whole run with it.
cat >"$WORK/release/prepare_from_template" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
mkdir -p -- "${*: -1}"
printf '%s' "$FAKE_REFERENCE" >"${*: -1}/reference"
case "${FAKE_BUILD:-finish}" in
    killed) kill -KILL "$PPID" ;;
    waits) printf 'started\n' >"$FAKE_WORK/started"; read -r _ <"$FAKE_WORK/go" ;;
esac
STUB
cat >"$WORK/release/capture_snapshot" <<'STUB'
#!/usr/bin/env bash
if [[ "$1" == --check-jail ]]; then exit "${FAKE_JAIL:-0}"; fi
printf 'sha256:%064d' 0 >"$1/generation.id"
STUB
# As the real installer does, it takes the lock on the incoming directory.
cat >"$WORK/release/install_generation" <<'STUB'
#!/usr/bin/env bash
exec 9<"$1/.incoming"
flock -w 10 9 || { printf 'the incoming directory is still locked\n' >&2; exit 1; }
rm -rf -- "$1/installed"
mv -- "$1/.incoming/$2" "$1/installed"
STUB
chmod +x "$WORK/release/"*

publish() {
    FAKE_BUILD="$1" FAKE_WORK="$WORK" FAKE_REFERENCE="$REFERENCE" "$PUBLISH" \
        "$WORK/release" "$WORK/root" "$REFERENCE" 1024 "$WORK/inputs" "$WORK/inputs" \
        "$WORK/inputs" "$WORK/inputs" "$WORK/inputs" "$WORK/inputs"
}

expect_staged() {
    local staged
    staged="$(find "$INCOMING" -mindepth 1 -maxdepth 1 | wc -l)"
    if (( staged != $1 )); then
        printf '%s: %s staging entries, expected %s\n' "$2" "$staged" "$1" >&2
        exit 1
    fi
}

if FAKE_JAIL=1 publish finish >"$WORK/refused.out" 2>&1; then
    printf 'an image was published without its jail\n' >&2
    exit 1
fi
[[ "$(<"$WORK/refused.out")" == *"in this host's jail"* && ! -e "$INCOMING" ]] ||
    { printf 'the missing jail was not what stopped the run\n' >&2; exit 1; }

(publish killed) >/dev/null 2>&1 && { printf 'the killed run succeeded\n' >&2; exit 1; }
expect_staged 2 "after a kill"
mkdir "$INCOMING/other-tool"

# One run is at work while another one starts, cleans up and finishes.
publish waits >"$WORK/waiting.out" &
waiting=$!
read -r _ <"$WORK/started"
publish finish >/dev/null
expect_staged 3 "beside a run at work and another tool's directory"
printf 'go\n' >"$WORK/go"
wait "$waiting" || { printf 'a run at work lost its staging directory\n' >&2; exit 1; }
[[ "$(<"$WORK/waiting.out")" =~ ^sha256:0{64}$ ]]
expect_staged 1 "after every run"

printf 'publish-template-generation shell contract passed\n'
