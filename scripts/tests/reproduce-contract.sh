#!/usr/bin/env bash
#
# Proves reproduce.sh prepares the machine it launches, and refuses a store built from another
# guest agent. Either mistake measures something other than what the run says. The tools are stubs.

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT

FIXTURE_WORK="$(mktemp -d)"
readonly FIXTURE_WORK
trap 'rm -rf -- "$FIXTURE_WORK"' EXIT

# shellcheck disable=SC1091
source "$TEST_REPO_ROOT/scripts/reproduce.sh"
# The wire contract is read from the crates, which the fixture does not hold.
contract_fingerprint() { printf 'contract\n'; }

fail() { printf '%s\n' "$1" >&2; exit 1; }

cd "$FIXTURE_WORK"
mkdir -p scripts target/release/examples "$(dirname "$AGENT_BIN")"
printf 'agent one' >"$AGENT_BIN"
printf 'kernel' >kernel
cat >scripts/prepare-generation.sh <<'STUB'
#!/usr/bin/env bash
mkdir -p "$2/ref-stub"
: >"$2/ref-stub/candidate.somacan"
printf '%s' "${SOMA_PREPARE_VCPUS:-1}" >"$2/ref-stub/vcpus"
STUB
cat >target/release/examples/capture_snapshot <<'STUB'
#!/usr/bin/env bash
mkdir -p "$1/snapshot"
: >"$1/snapshot/state.somasnap"
STUB
chmod +x scripts/prepare-generation.sh target/release/examples/capture_snapshot

# The sourced script reads these by design.
# shellcheck disable=SC2034
IMAGE=node:22 VCPUS=2 ROOT_DIR="$FIXTURE_WORK/root" KERNEL=kernel FS_TOOLS=none
prepare >/dev/null
[[ "$(cat "$STORE_DIR/ref-stub/vcpus")" == 2 ]] || fail 'the entry was not prepared at the vCPUs it is launched at'
verify_store >/dev/null || fail 'a store just prepared was refused'

printf 'agent two' >"$AGENT_BIN"
if said="$(verify_store 2>&1)"; then fail 'a store built from another agent was accepted'; fi
[[ "$said" == *'built with agent'* ]] || fail "the store was refused for another reason: $said"

expect_refusal() {
    local reason="$1" said
    shift
    if said="$("$@" 2>&1)"; then fail "accepted where it should refuse with '$reason'"; fi
    [[ "$said" == *"$reason"* ]] || fail "expected a refusal naming '$reason', got: $said"
}

# A digest that cannot be taken never passes for one that matches, on either side.
stamp="$STORE_DIR/$STAMP_NAME"
write_stamp
grep -v '^agent=' "$stamp" >stamp.old
cp stamp.old "$stamp"
expect_refusal 'does not record the agent' verify_store
rm "$AGENT_BIN"
expect_refusal 'could not digest' verify_store
expect_refusal 'could not digest' write_stamp
cmp -s stamp.old "$stamp" || fail 'a stamp was written without the agent digest'

# A directory the caller names is measured or refused: preparing one would first empty it.
mkdir named
printf 'mine' >named/file
STORE_OVERRIDE="$FIXTURE_WORK/named"
expect_refusal 'is not a prepared store' prepare
[[ "$(cat named/file)" == mine ]] || fail 'the directory given with --store was emptied'
STORE_OVERRIDE="$FIXTURE_WORK/missing"
expect_refusal 'is not a prepared store' prepare
[[ ! -e missing ]] || fail 'a store that does not exist was made'
mkdir named/ref-stub
STORE_OVERRIDE="$FIXTURE_WORK/named"
prepare
expect_refusal 'has no .soma-reproduce-stamp' verify_store
[[ "$(cat named/file)" == mine ]] || fail 'the store given with --store was emptied'

printf 'reproduce contract passed\n'
