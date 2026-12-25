#!/usr/bin/env bash
#
# Whether this run can produce a number that means what it says.
#
# Sourced by reproduce.sh, which owns the steps; this file owns the refusals. Every check here
# exists because skipping it produces a plausible wrong answer rather than an error: a store with
# no captured snapshot cold boots and reads about fifteen times slower, a shape that differs from
# the capture shape is refused before a machine exists, and a store built against an older wire
# contract cannot launch at all.
#
# Each function uses the log() and die() defined by the caller, and reads the caller's shape
# variables. It is not executable on its own.

# The versions that decide whether a prepared store can still be launched. A store built before
# any of these changed cannot restore, and the mismatch is what this script reports rather than
# letting the launch fail with a message about bytes.
contract_fingerprint() {
    local pairs=(
        "crates/soma-generation/src/generation/contracts.rs:_VERSION: u16 ="
        "crates/soma-generation/src/generation/initramfs.rs:INITRAMFS_LAYOUT_VERSION"
        "crates/soma-generation/src/generation/manifest.rs:MANIFEST_SCHEMA_VERSION"
        "crates/soma-kvm/src/snapshot/manifest.rs:SCHEMA_VERSION"
        "crates/soma-guest/src/launch_page/wire.rs:PAGE_SCHEMA_VERSION"
    )
    local pair file pattern found
    for pair in "${pairs[@]}"; do
        file="${pair%%:*}"
        pattern="${pair#*:}"
        [[ -f "$file" ]] || die "the wire contract file $file is missing; the checkout is not SOMA"
        found="$(grep -F "$pattern" "$file" | grep -F 'const' || true)"
        [[ -n "$found" ]] || die "no $pattern in $file; update contract_fingerprint in this script"
        printf '%s %s\n' "$file" "$found"
    done | tr -s '[:space:]' ' ' | sha256sum | cut -c1-16
}

preflight() {
    log "preflight"
    [[ "$(uname -s)" == "Linux" && "$(uname -m)" == "x86_64" ]] || \
        die "the KVM engine runs on Linux x86_64 only, found $(uname -s) $(uname -m)"
    [[ -r /dev/kvm && -w /dev/kvm ]] || \
        die "/dev/kvm is not readable and writable by this account; scripts/setup-host.sh fixes that"

    if ! command -v cargo >/dev/null 2>&1 && [[ -f "$HOME/.cargo/env" ]]; then
        # cargo is on the interactive PATH only, which is why non-interactive runs fail here.
        # shellcheck source=/dev/null
        . "$HOME/.cargo/env"
    fi
    local tool
    for tool in cargo skopeo python3 sha256sum; do
        command -v "$tool" >/dev/null 2>&1 || die "$tool is not on PATH; scripts/setup-host.sh installs it"
    done

    # kernel/out is a symlink to a built kernel tree. On a host where that link dangles every
    # prepare fails deep inside skopeo output, so name it here instead.
    if [[ -L kernel/out && ! -d kernel/out ]]; then
        die "kernel/out is a dangling symlink to $(readlink kernel/out); build it with kernel/build.sh or repoint the link"
    fi
    [[ -e kernel/out ]] || die "kernel/out does not exist; run scripts/build-soma.sh"
    KERNEL="$(python3 kernel/check-build.py --image)"
    [[ -f "$KERNEL" ]] || die "no built kernel $KERNEL; run scripts/build-soma.sh"

    [[ -d "$FS_TOOLS/erofs" && -d "$FS_TOOLS/e2fsprogs" ]] || \
        die "$FS_TOOLS has no erofs/ and e2fsprogs/; run scripts/build-fs-tools.sh or pass --fs-tools"

    local positive
    for positive in MEM_MIB DISK_MIB VCPUS SAMPLES CONCURRENCY; do
        [[ "${!positive}" =~ ^[1-9][0-9]*$ ]] || die "--${positive,,} must be a positive integer, found ${!positive}"
    done
    require_prepared_store
    printf '  host ok, kernel %s\n' "$KERNEL"
}

# Preparing replaces the whole directory, so one the caller named is measured or refused, and
# never prepared.
require_prepared_store() {
    [[ -n "$STORE_OVERRIDE" && ! -f "$STORE_OVERRIDE/$STAMP_NAME" ]] || return 0
    compgen -G "$STORE_OVERRIDE/ref-*" >/dev/null || \
        die "$STORE_OVERRIDE is not a prepared store: it has no $STAMP_NAME and no ref-* entry; name a prepared one, or leave --store out to prepare one under --root"
}

store_path() {
    local slug
    slug="$(printf '%s' "$IMAGE" | tr -c 'A-Za-z0-9._-' '-')"
    printf '%s/store/%s-%s-%s-%s\n' "$ROOT_DIR" "$slug" "$VCPUS" "$MEM_MIB" "$DISK_MIB"
}

# Dies rather than print nothing: two digests that both failed would compare as equal.
input_digest() {
    local found
    found="$(sha256sum -- "$1" | cut -d' ' -f1)" || true
    [[ "$found" =~ ^[0-9a-f]{64}$ ]] || die "could not digest $1, so what the store was built from is unknown"
    printf '%s\n' "$found"
}

write_stamp() {
    local agent kernel
    agent="$(input_digest "$AGENT_BIN")" || exit 1
    kernel="$(input_digest "$KERNEL")" || exit 1
    cat >"$STORE_DIR/$STAMP_NAME" <<EOF
image=$IMAGE
vcpus=$VCPUS
memory_mib=$MEM_MIB
storage_mib=$DISK_MIB
contract=$(contract_fingerprint)
agent=$agent
kernel=$kernel
EOF
}

# Refuses a store that cannot answer the launch that is about to be made. Every branch names the
# store, what it holds, what was asked for, and the one command that resolves it.
verify_store() {
    log "verifying the prepared store"
    local stamp="$STORE_DIR/$STAMP_NAME" want
    want="$(contract_fingerprint)"
    [[ -f "$stamp" ]] || die "$STORE_DIR has no $STAMP_NAME, so what it was built against is unknown; treat it as stale and delete it, then rerun"

    local key expected
    for key in image vcpus memory_mib storage_mib; do
        case "$key" in
            image) expected="$IMAGE" ;; vcpus) expected="$VCPUS" ;;
            memory_mib) expected="$MEM_MIB" ;; *) expected="$DISK_MIB" ;;
        esac
        local have
        have="$(grep "^$key=" "$stamp" | cut -d= -f2- || true)"
        [[ "$have" == "$expected" ]] || die "$STORE_DIR was captured at $key=$have but this run asks for $expected; a restore must match the capture shape exactly, so prepare a separate store for it"
    done

    local have_contract
    have_contract="$(grep '^contract=' "$stamp" | cut -d= -f2- || true)"
    [[ "$have_contract" == "$want" ]] || die "$STORE_DIR was built against wire contract $have_contract and this checkout is $want; the store is stale and cannot launch, delete it and rerun"

    # A Generation embeds its agent and binds its kernel, so a store built from others measures them
    # and not this checkout. A stamp with no such line is from before they were recorded.
    local input path want_input have_input
    for input in agent kernel; do
        path="$AGENT_BIN"
        [[ "$input" == agent ]] || path="$KERNEL"
        want_input="$(input_digest "$path")" || exit 1
        have_input="$(grep "^$input=" "$stamp" | cut -d= -f2- || true)"
        [[ -n "$have_input" ]] || die "$STORE_DIR does not record the $input it was built with, so its stamp predates this check; the store is stale, delete it and rerun"
        [[ "$have_input" == "$want_input" ]] || die "$STORE_DIR was built with $input $have_input, not the one at $path; the store is stale, delete it and rerun"
    done

    ENTRY="$(compgen -G "$STORE_DIR/ref-*" | head -1 || true)"
    [[ -n "$ENTRY" ]] || die "$STORE_DIR holds no ref-* entry; delete the store and rerun to prepare it"
    [[ -f "$ENTRY/candidate.somacan" ]] || die "$ENTRY has no candidate.somacan; the prepare step did not finish, delete the store and rerun"

    # A prepared entry with no snapshot does not refuse. It cold boots, about fifteen times
    # slower, and reads exactly like a working measurement. That is the silent failure.
    [[ -d "$ENTRY/snapshot" && -f "$ENTRY/snapshot/state.somasnap" ]] || \
        die "$ENTRY has no captured snapshot, so every launch would cold boot and report a number about fifteen times slower with no error; capture it with target/release/examples/capture_snapshot $ENTRY $MEM_MIB"
    printf '  entry %s\n  shape %s vCPU, %s MiB memory, %s MiB storage, contract %s\n' \
        "$ENTRY" "$VCPUS" "$MEM_MIB" "$DISK_MIB" "$want"
}
