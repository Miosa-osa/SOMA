#!/usr/bin/env bash
#
# Compiles a desktop image (workloads/desktop) into a captured, launchable Generation.
#
# A desktop Generation is an ordinary SOMA Generation: the same guest agent and devices as every
# other, on the desktop kernel variant (version 1 plus input and uinput), at a desktop shape,
# with a network device so a guest port (the viewer) can be tunnelled to.
# This script does the three steps that turn a local image into one, and refuses to stop halfway:
#
#   1. save the image from the local Docker daemon to an archive (skopeo cannot read the daemon of
#      a current Docker, so the archive is the exchange format; see scripts/stepa-gate.sh),
#   2. compile it with scripts/prepare-generation.sh at the shape, with a network device,
#   3. capture its snapshot at the same memory size, which certifies and promotes the Generation.
#
# Run it as root from the repository root on the KVM host, after build-soma.sh, build-fs-tools.sh
# and `cargo build --release -p soma-generation --example prepare_generation -p soma-local
# --example capture_snapshot`.
#
# The capture boots the image in the jail of the host's sandboxes: export SOMA_JAIL_CGROUP_ROOT,
# SOMA_JAIL_ROOT_PARENT and SOMA_VMM_BINARY as soma-api has them, or SOMA_CAPTURE_JAIL=0 on a host
# without a jail.
#
# Usage:
#   scripts/desktop-generation.sh <local-image> <reference> <store-dir> <fs-tools-dir> [shape]
#
# The reference names the entry (soma-api launches it by that name); the image is only its source.
# Shapes are the platform's computer sizes that fit the version 2 machine contract and a writable
# size the version 2 compiler profile builds:
#   small   2 vCPUs, 4096 MiB, 20480 MiB writable (default)
#   medium  4 vCPUs, 8192 MiB, 20480 MiB writable
#
# A machine can only be resized live inside what its Generation booted with: its vCPUs, and its
# boot memory plus the memory device's region (1024 MiB unless a ceiling is declared).
# Two settings give a desktop room to grow, and both are fixed at capture, not per instance:
#   SOMA_PREPARE_VCPUS        the vCPUs the Generation boots, from the shape's own up to 8; a
#                             launch that asks for fewer is held to them by its CPU quota
#   SOMA_PREPARE_CEILING_MIB  the most memory an instance can be grown to, above the shape's
#                             memory and at most 16384 (the resizable machine contract's limit)
# Unset, the Generation boots exactly the shape, as before.
#
# Example:
#   scripts/desktop-generation.sh soma-desktop:2 soma-desktop:small-2 /srv/soma/prepared /srv/soma/fs-tools

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
readonly REPO_ROOT
cd "$REPO_ROOT"

IMAGE="${1:?usage: desktop-generation.sh <local-image> <reference> <store-dir> <fs-tools-dir> [shape]}"
REFERENCE="${2:?reference}"
STORE="${3:?store directory}"
FS_TOOLS="${4:?fs-tools directory}"
SHAPE="${5:-small}"
ARCHIVE=""

die() { printf 'desktop-generation: %s\n' "$1" >&2; exit 1; }
log() { printf '\n==> %s\n' "$1"; }

cleanup() {
    if [[ -n "$ARCHIVE" && -f "$ARCHIVE" ]]; then
        rm -f -- "$ARCHIVE"
    fi
}
trap cleanup EXIT

case "$SHAPE" in
    small) VCPUS=2 MEMORY_MIB=4096 STORAGE_MIB=20480 ;;
    medium) VCPUS=4 MEMORY_MIB=8192 STORAGE_MIB=20480 ;;
    *) die "unknown shape $SHAPE (small or medium)" ;;
esac

# Room to grow is checked here, before the image is saved, with the limits of the machine
# contract a desktop is built under (8 vCPUs and 16384 MiB with the memory device).
BOOT_VCPUS="${SOMA_PREPARE_VCPUS:-$VCPUS}"
CEILING_MIB="${SOMA_PREPARE_CEILING_MIB:-}"
EXTRA_VOLUMES="${SOMA_PREPARE_EXTRA_VOLUMES:-0}"
if [[ ! "$EXTRA_VOLUMES" =~ ^[0-4]$ ]]; then
    die "SOMA_PREPARE_EXTRA_VOLUMES must be between 0 and 4, got '$EXTRA_VOLUMES'"
fi
if ! [[ "$BOOT_VCPUS" =~ ^[0-9]+$ ]] || (( BOOT_VCPUS < VCPUS || BOOT_VCPUS > 8 )); then
    die "SOMA_PREPARE_VCPUS must be between $VCPUS (the $SHAPE shape) and 8, got '$BOOT_VCPUS'"
fi
if [[ -n "$CEILING_MIB" ]]; then
    if ! [[ "$CEILING_MIB" =~ ^[0-9]+$ ]] || (( CEILING_MIB <= MEMORY_MIB || CEILING_MIB > 16384 )); then
        die "SOMA_PREPARE_CEILING_MIB must be above $MEMORY_MIB and at most 16384, got '$CEILING_MIB'"
    fi
fi

readonly CAPTURE_BIN="$REPO_ROOT/target/release/examples/capture_snapshot"
[[ -x "$CAPTURE_BIN" ]] || die "no capture tool; build it: cargo build --release -p soma-local --example capture_snapshot"
"$CAPTURE_BIN" --check-jail || die "the image would not be booted in this host's jail"
command -v docker >/dev/null || die "docker is required to read the local image"
# The desktop binds the desktop kernel variant (input and uinput, for the viewer), not version 1.
KERNEL="${SOMA_KERNEL:-$(python3 kernel/check-build.py --image --variant desktop)}"
[[ -f "$KERNEL" ]] || die "no desktop kernel $KERNEL; run kernel/build-variant.sh desktop first"
docker image inspect "$IMAGE" >/dev/null 2>&1 || die "no local image $IMAGE; build workloads/desktop first"
docker run --rm --network none --entrypoint /bin/sh "$IMAGE" -c \
    'test -x /usr/local/sbin/soma-desktop-session && test -x /opt/cua-driver/cua-driver' ||
    die "$IMAGE is not a desktop image: it has no soma-desktop-session or cua-driver"

mkdir -p "$STORE"
ENTRY="$STORE/ref-$(printf '%s' "$REFERENCE" | sha256sum | cut -d' ' -f1)"
[[ ! -e "$ENTRY" ]] || die "$ENTRY already exists; a new image needs a new reference"

log "saving $IMAGE to an archive"
ARCHIVE="$(mktemp "$STORE/.desktop-image.XXXXXXXX.tar")"
docker save -o "$ARCHIVE" "$IMAGE"

log "compiling $REFERENCE at $SHAPE ($VCPUS vCPUs, $MEMORY_MIB MiB, $STORAGE_MIB MiB writable)"
log "room to grow: boots $BOOT_VCPUS vCPUs, memory ceiling ${CEILING_MIB:-$((MEMORY_MIB + 1024))} MiB"
# The warm plan reads the session's programs and libraries once at the capture point, so every
# restored desktop finds them in memory (workloads/desktop/session/warm-pages.sh). The capture
# below is what makes this entry restore rather than cold boot, so the prepare step is
# allowed to end on a cold-boot-only entry and this script is the one that refuses to.
# A computer keeps its files across stop and start, so a desktop is always captured with its
# durable data volume (compiler profile 4) and every launch binds the customer's volume.
SOMA_KERNEL="$KERNEL" \
SOMA_IMAGE_SOURCE="docker-archive:$ARCHIVE" \
SOMA_PREPARE_VCPUS="$BOOT_VCPUS" \
SOMA_PREPARE_CEILING_MIB="$CEILING_MIB" \
SOMA_PREPARE_NETWORK=public_internet \
SOMA_PREPARE_PERSISTENCE=1 \
SOMA_PREPARE_EXTRA_VOLUMES="$EXTRA_VOLUMES" \
SOMA_ALLOW_COLD_BOOT_ENTRY=1 \
SOMA_CAPTURE_WARM="${SOMA_CAPTURE_WARM-/bin/sh /usr/local/libexec/soma-desktop/warm-pages.sh}" \
    ./scripts/prepare-generation.sh "$REFERENCE" "$STORE" "$FS_TOOLS" "$MEMORY_MIB" "$STORAGE_MIB"
rm -f -- "$ARCHIVE"
ARCHIVE=""

log "capturing the snapshot at $MEMORY_MIB MiB"
"$CAPTURE_BIN" "$ENTRY" "$MEMORY_MIB"
[[ -f "$ENTRY/snapshot/state.somasnap" && -s "$ENTRY/generation.id" ]] ||
    die "the capture did not certify $ENTRY; it would cold boot"
grep -q 'soma.net=eth0' <(tr -c '[:print:]' '\n' <"$ENTRY/candidate.somacan") ||
    die "$ENTRY has no network device, so no guest port could ever be tunnelled to"
if (( EXTRA_VOLUMES > 0 )); then
    grep -q "soma.extra_volumes=${EXTRA_VOLUMES}" <(tr -c '[:print:]' '\n' <"$ENTRY/candidate.somacan") ||
        die "$ENTRY is missing soma.extra_volumes=${EXTRA_VOLUMES} on its kernel command line"
fi

log "done"
printf '  reference:  %s\n  entry:      %s\n  generation: %s\n  shape:      %s vCPUs, %s MiB, %s MiB writable\n' \
    "$REFERENCE" "$ENTRY" "$(cat "$ENTRY/generation.id")" "$VCPUS" "$MEMORY_MIB" "$STORAGE_MIB"
printf '  grows to:   %s vCPUs, %s MiB\n' "$BOOT_VCPUS" "${CEILING_MIB:-$((MEMORY_MIB + 1024))}"
printf '  lower:      %s\n' "$(du -sh "$ENTRY/store" | cut -f1)"
