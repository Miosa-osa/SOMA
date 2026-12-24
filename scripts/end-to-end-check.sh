#!/usr/bin/env bash
#
# Walks the whole documented flow on one host and says which stage broke.
#
# Unit tests prove parts. This proves the join: host readiness, build, Generation compilation,
# snapshot capture, a sandbox that runs a command through the public command line, the platform's
# file contract through the public runner, and a cleanup that left nothing behind. Every stage
# records passed, failed, or skipped with a bounded detail string, results are written machine
# readable, and the summary names the first failing stage. A failure is never worked around:
# later stages are marked skipped so the break stays visible.
# It never writes to a shared store, compiling its own Generation into its own work directory and
# running against its own state root and head directory, so the cleanup proof can be exact.
#
# Usage:
#   end-to-end-check.sh [--image REF] [--work DIR] [--fs-tools DIR] [--expect REGEX]
#                       [--with-host-setup] [--purge] [--accept-unverified CHECK[,CHECK]]
#                       [--command CMD ARG...]
#
# It exits 0 when every stage passed and every cleanup check was made, 1 when a stage failed, 2 on
# a usage or platform error, and 3 when every stage passed but a cleanup check could not be made.
# --accept-unverified names the checks (processes, netns, nftables) this host is known to be unable
# to show the caller, and a run that could not make one of those still exits 0 and says so.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
readonly REPO_ROOT
readonly MUSL_TARGET="x86_64-unknown-linux-musl"
cd "$REPO_ROOT" || exit 2

# The record lives beside this script; it owns the stages, the sibling owns what is written down
# about them: how a stage is timed and classified, and how the run is reported at the end.
# shellcheck source=scripts/end-to-end-record.sh
source "$REPO_ROOT/scripts/end-to-end-record.sh"
# shellcheck source=scripts/end-to-end/surfaces.sh
source "$REPO_ROOT/scripts/end-to-end/surfaces.sh"

IMAGE="node:22"
# The shape the Generation is built at and every run asks for. A run at any other storage size is
# refused, and the command line's own default (10240 MiB) is a class profile version 1 does not
# admit, so the two are stated together rather than left to two different defaults (SOMA#150).
MEMORY_MIB=1024
STORAGE_MIB=4096
WORK=""
FS_TOOLS="$REPO_ROOT/fs-tools"
EXPECT="^v[0-9]"
GUEST_COMMAND=(/usr/local/bin/node --version)
RUN_SETUP=0
PURGE=0
ACCEPT_UNVERIFIED=""
DETAIL=""
FIRST_FAILURE=""
ENTRY=""
STATE_BASE=""
RUNNER_BASE=""
declare -a NAMES=() STATUSES=() DETAILS=() DURATIONS=()

log() { printf '\n==> %s\n' "$1"; }
die() { printf '%s\n' "$1" >&2; exit 2; }

# Without errexit a `shift 2` with one argument left shifts nothing, and the loop never ends.
valued() { (( $1 >= 2 )) || die "$2 needs a value"; }
parse_args() {
    while (( $# > 0 )); do
        case "$1" in
            --image) valued $# "$1"; IMAGE="$2"; shift 2 ;;
            --work) valued $# "$1"; WORK="$2"; shift 2 ;;
            --fs-tools) valued $# "$1"; FS_TOOLS="$2"; shift 2 ;;
            --expect) valued $# "$1"; EXPECT="$2"; shift 2 ;;
            --accept-unverified) valued $# "$1"; ACCEPT_UNVERIFIED="$2"; shift 2 ;;
            --with-host-setup) RUN_SETUP=1; shift ;;
            --purge) PURGE=1; shift ;;
            --command) shift; GUEST_COMMAND=("$@"); break ;;
            *) die "unknown argument: $1" ;;
        esac
    done
    [[ ",${ACCEPT_UNVERIFIED//,/,,}," =~ ^(,(processes|netns|nftables)?,)*$ ]] ||
        die "--accept-unverified takes processes, netns or nftables, not: $ACCEPT_UNVERIFIED"
    [[ -n "$WORK" ]] || WORK="$(mktemp -d "${TMPDIR:-/tmp}/soma-e2e.XXXXXXXX")"
    mkdir -p "$WORK" || die "cannot create the work directory $WORK"
    WORK="$(cd "$WORK" && pwd -P)"
    STORE="$WORK/prepared"
    HEAD_DIR="$WORK/heads"
    STATE_ROOT="$WORK/state"
    # A short name: a machine socket lives under this root, and a socket path over 108 bytes
    # fails the launch as an unsupported backend (SOMA#171).
    RUNNER_STATE="$WORK/rf"
    LOG_DIR="$WORK/logs"
    mkdir -p "$STORE" "$HEAD_DIR" "$STATE_ROOT" "$LOG_DIR"
    if ! command -v cargo >/dev/null 2>&1 && [[ -r "${CARGO_HOME:-$HOME/.cargo}/env" ]]; then
        # setup-host.sh installs rustup with --no-modify-path, so a non-login shell lacks it.
        # shellcheck disable=SC1091
        source "${CARGO_HOME:-$HOME/.cargo}/env"
    fi
}

# Stage 1. The host carries what setup-host.sh and build-fs-tools.sh are supposed to leave behind.
stage_host_setup() {
    local notes=() failed=0
    if (( RUN_SETUP )); then
        ./scripts/setup-host.sh || return 1
        ./scripts/build-fs-tools.sh "$FS_TOOLS" || return 1
    fi
    check() {
        local label="$1"; shift
        if "$@" >/dev/null 2>&1; then notes+=("$label=ok"); else notes+=("$label=MISSING"); failed=1; fi
    }
    check kvm bash -c '[ -c /dev/kvm ] && [ -w /dev/kvm ]'
    check virt grep -Eq 'vmx|svm' /proc/cpuinfo
    check cgroup2 test -f /sys/fs/cgroup/cgroup.controllers
    check skopeo command -v skopeo
    check cargo command -v cargo
    check python3 command -v python3
    check docker docker info
    check musl bash -c "rustup target list --installed | grep -qx '$MUSL_TARGET'"
    check fs_tools bash -c "ls '$FS_TOOLS/erofs' '$FS_TOOLS/e2fsprogs' | grep -q ."
    notes+=("head_fs=$(findmnt -no FSTYPE --target "$HEAD_DIR" 2>/dev/null || echo unknown)")
    DETAIL="${notes[*]}"
    return "$failed"
}

# Stage 2. The three artifacts a KVM host launches from, built from this checkout.
stage_build() {
    ./scripts/build-soma.sh || return 1
    local kernel agent="target/$MUSL_TARGET/release/soma-guest-agent"
    kernel="$(compgen -G 'kernel/out/vmlinux-*-soma-v1' | head -1)"
    [[ -x target/release/soma ]] || { DETAIL="target/release/soma is missing"; return 1; }
    [[ -f "$agent" ]] || { DETAIL="the guest agent is missing"; return 1; }
    [[ -n "$kernel" ]] || { DETAIL="no built kernel under kernel/out"; return 1; }
    DETAIL="soma=$(sha256sum target/release/soma | cut -c1-12) kernel=$(basename "$kernel")"
    DETAIL="$DETAIL agent=$(sha256sum "$agent" | cut -c1-12)"
}

# Stage 3. One OCI image compiled into a launchable Generation in a private prepared store.
stage_prepare_generation() {
    # The entry is cold boot only until the next stage captures its snapshot, which is the order
    # this check runs in, so the prepare script's refusal of such an entry is accepted here.
    SOMA_ALLOW_COLD_BOOT_ENTRY=1 \
        ./scripts/prepare-generation.sh "$IMAGE" "$STORE" "$FS_TOOLS" "$MEMORY_MIB" "$STORAGE_MIB" \
        || return 1
    ENTRY="$(compgen -G "$STORE/ref-*" | head -1)"
    [[ -n "$ENTRY" && -d "$ENTRY" ]] || { DETAIL="no prepared entry was published"; return 1; }
    [[ -f "$ENTRY/candidate.somacan" ]] || { DETAIL="the entry has no candidate"; return 1; }
    [[ -d "$ENTRY/store" ]] || { DETAIL="the entry has no artifact store"; return 1; }
    local reference
    reference="$(cat "$ENTRY/reference")"
    [[ "$reference" == "$IMAGE" ]] || { DETAIL="entry names $reference, not $IMAGE"; return 1; }
    DETAIL="entry=$(basename "$ENTRY") candidate=$(stat -c%s "$ENTRY/candidate.somacan")B"
    DETAIL="$DETAIL store=$(du -sh "$ENTRY/store" | cut -f1)"
}

# Stage 4. The snapshot every later launch restores from, taken at the agent's repair point.
stage_capture_snapshot() {
    cargo build --release -p soma-local --example capture_snapshot || return 1
    ./target/release/examples/capture_snapshot "$ENTRY" || return 1
    local state="$ENTRY/snapshot/state.somasnap" overlay="$ENTRY/snapshot/overlay.raw"
    [[ -f "$state" ]] || { DETAIL="no snapshot state was written"; return 1; }
    [[ -f "$overlay" ]] || { DETAIL="no sterile overlay template was written"; return 1; }
    DETAIL="state=$(du -h "$state" | cut -f1) overlay=$(du -h "$overlay" | cut -f1)"
}

# Runs one command in a fresh sandbox and judges the envelope against an expected stdout regex.
soma_run_command() {
    local tag="$1" expect="$2"
    shift 2
    SOMA_GENERATION_STORE="$STORE" \
    SOMA_HEAD_DIR="$HEAD_DIR" \
        ./target/release/soma --format json --backend kvm --state-root "$STATE_ROOT" \
        run --memory-mib "$MEMORY_MIB" --storage-mib "$STORAGE_MIB" "$IMAGE" -- "$@" \
        >"$WORK/run-$tag.json" 2>"$WORK/run-$tag.err"
    python3 ./scripts/end-to-end/inspect-run.py "$WORK/run-$tag.json" "$expect"
}

soma_run() { soma_run_command "$1" "$EXPECT" "${GUEST_COMMAND[@]}"; }

# Stage 5. Two sandboxes, one after the other, each running the command and reporting its cleanup.
# Two rather than one because the first creates the durable state a fresh state root has never
# held, and only the second can show that a steady-state run adds nothing to it.
stage_run_sandbox() {
    probe before || return 1
    local first second
    first="$(soma_run first)" || { DETAIL="first run: $first"; return 1; }
    STATE_BASE="$(state_fingerprint "$STATE_ROOT")"
    second="$(soma_run second)" || { DETAIL="second run: $second"; return 1; }
    DETAIL="first: $first | second: $second"
}

# Stage 6. The platform's file contract through the public runner, against a machine booted from
# the same Generation: every call a client makes, a file larger than two transfers uploaded,
# downloaded and read back byte for byte, and hashed by the guest itself. It runs before the
# cleanup proof, so the head directory that proof inspects covers this sandbox too.
stage_runner_files() {
    cargo build --release -p soma-api --example runner_files || return 1
    local transcript="$WORK/runner-files.txt"
    mkdir -p "$RUNNER_STATE"
    if ! SOMA_GENERATION_STORE="$STORE" \
        SOMA_HEAD_DIR="$HEAD_DIR" \
        ./target/release/examples/runner_files "$RUNNER_STATE" "$IMAGE" "$MEMORY_MIB" "$STORAGE_MIB" \
        >"$transcript" 2>"$WORK/runner-files.err"; then
        DETAIL="$(tail -1 "$WORK/runner-files.err")"
        return 1
    fi
    RUNNER_BASE="$(state_fingerprint "$RUNNER_STATE")"
    DETAIL="$(tail -1 "$transcript")"
}

# Stage 7. A 12 KB heredoc reaches the guest as one argument of `sh -lc`, the shape ComputeSDK's
# cpu-burst bench sends as one command string, which was refused at 4096 bytes before (ADR 0051).
stage_large_command() {
    local lines=230 script heredoc
    script="$(large_script "$lines")"
    heredoc="$(soma_run_command heredoc "^heredoc lines *$(( lines + 1 ))\$" /bin/sh -lc "$script")" \
        || { DETAIL="heredoc of ${#script} bytes: $heredoc"; return 1; }
    DETAIL="heredoc of ${#script} bytes: $heredoc"
}

# A shell command that writes a script of `lines` padding lines through a heredoc, then runs it.
large_script() {
    local line
    printf "cat > /tmp/soma-e2e-large.sh <<'SOMA_E2E_EOF'\n"
    for (( line = 1; line <= $1; line++ )); do
        printf '# padding line %04d of a script written by a heredoc\n' "$line"
    done
    # shellcheck disable=SC2016 # expanded by the guest's shell, not this one
    printf 'echo "heredoc lines $(wc -l < /tmp/soma-e2e-large.sh)"\nSOMA_E2E_EOF\n'
    printf 'sh /tmp/soma-e2e-large.sh\n'
}

# Stage 8. Nothing of the sandboxes outlived them.
stage_cleanup_proof() {
    settle_processes
    probe after
    local checks="$WORK/cleanup-checks.tsv" leaked=0 notes=()
    : >"$checks"
    verdict() {
        printf '%s\t%s\t%s\n' "$1" "$2" "$3" >>"$checks"
        notes+=("$1=$2")
        [[ "$2" != leaked ]] || leaked=1
    }
    local heads after
    # A head is a file. The empty shard directories (h00 to h15) are the head store's own layout,
    # made once by the first launch that uses the sharded store, and are not a leak.
    heads="$(find "$HEAD_DIR" -mindepth 1 ! -type d | wc -l)"
    if (( heads == 0 )); then verdict overlay_heads clean "the head directory holds no head file"
    else verdict overlay_heads leaked "$heads entries left in $HEAD_DIR"; fi
    local blind
    # A process of this run that is seen is a leak whatever else is hidden. With none seen, the
    # check is clean only when nothing stood between this user and the processes that could be one.
    blind="$(process_blind_spot)"
    if [[ -z "$blind" || -n "$(comm -13 "$WORK/procs.before" "$WORK/procs.after")" ]]; then
        differed processes "$WORK/procs.before" "$WORK/procs.after" "processes of this run"
    else
        verdict processes unverified "$blind"
    fi
    compared netns "$WORK/netns.before" "$WORK/netns.after" "network namespaces"
    compared nftables "$WORK/nft.before" "$WORK/nft.after" "nftables tables"
    after="$(state_fingerprint "$STATE_ROOT")"
    if [[ "$after" == "$STATE_BASE" ]]; then
        verdict state_root clean "$after, unchanged across every run after the first"
    else
        verdict state_root leaked "went from $STATE_BASE to $after across one run"
    fi
    # Its one run writes records and a journal, which stay. A machine's socket does not, and
    # nothing still writes there once the stage has ended.
    after="$(state_fingerprint "$RUNNER_STATE")"
    if [[ -n "$(find "$RUNNER_STATE" -type s)" ]]; then
        verdict runner_state leaked "a machine socket is left in $RUNNER_STATE"
    elif [[ "$after" == "$RUNNER_BASE" ]]; then
        verdict runner_state clean "$after and no socket, unchanged since its stage ended"
    else
        verdict runner_state leaked "went from $RUNNER_BASE to $after after its stage ended"
    fi
    DETAIL="${notes[*]}"
    return "$leaked"
}

main() {
    parse_args "$@"
    [[ "$(uname -s)" == Linux ]] || die "the end to end check needs a Linux KVM host"
    log "work directory $WORK"
    run_stage host_setup stage_host_setup
    run_stage build stage_build
    run_stage prepare_generation stage_prepare_generation
    run_stage capture_snapshot stage_capture_snapshot
    run_stage run_sandbox stage_run_sandbox
    run_stage runner_files stage_runner_files
    run_stage large_command stage_large_command
    run_stage cleanup_proof stage_cleanup_proof
    local status=0
    summarize || status=$?
    # The prepared store, heads, and state root are large; the results and logs are the record.
    (( ! PURGE )) || rm -rf -- "$STORE" "$HEAD_DIR" "$STATE_ROOT" "$RUNNER_STATE"
    return "$status"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
