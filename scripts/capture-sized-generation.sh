#!/usr/bin/env bash
#
# Prepares and captures one sized Generation (G10, G20 or G40) of a sandbox image for one CPU class.
#
# Usage (run as root on a host of the target CPU class, from the directory that holds the inputs):
#   capture-sized-generation.sh <G10|G20|G40> <reference-suffix> <work-dir>
#
# <work-dir> holds: fs-tools/ (or set FS_TOOLS), in/{prepare_generation,capture_snapshot,vmlinux-soma-v1,config-x86_64-soma-v1,soma-guest-agent.pinned}
# and oci/ (the image as an OCI layout). The entry is written to <work-dir>/store/ref-<sha256 of the reference>.
#
# The capture boots the image in the jail of the host's sandboxes: export SOMA_JAIL_CGROUP_ROOT,
# SOMA_JAIL_ROOT_PARENT and SOMA_VMM_BINARY as soma-api has them, or SOMA_CAPTURE_JAIL=0 on a host
# without a jail.
#
# The flags below are what the customer-facing sized Generations carry. Leaving SOMA_PREPARE_NETWORK or
# SOMA_PREPARE_VCPUS out builds an entry with no network device or the wrong vCPU count, which soma-api answers
# with workload_rejected and no detail (found the hard way on 2026-10-12), so they are set here and checked by
# check-candidate-devices.sh before an entry is installed.
set -euo pipefail

NAME="${1:?G10|G20|G40}"
SUFFIX="${2:?reference suffix, e.g. b2 (a new image needs a new reference: the reference is bound into the entry)}"
W="$(cd "${3:?work dir}" && pwd -P)"
FS_TOOLS="${FS_TOOLS:-${W}/fs-tools}"   # the pinned erofs and e2fsprogs tools (build-fs-tools.sh)
EXTRA_VOLUMES="${SOMA_PREPARE_EXTRA_VOLUMES:-0}"
if [[ ! "${EXTRA_VOLUMES}" =~ ^[0-4]$ ]]; then
    echo "SOMA_PREPARE_EXTRA_VOLUMES must be 0..=4, got '${EXTRA_VOLUMES}'" >&2
    exit 2
fi

case "${NAME}" in
    G10) DISK=10240 ;;
    G20) DISK=20480 ;;
    G40) DISK=40960 ;;
    *) echo "unknown class ${NAME}" >&2; exit 2 ;;
esac

REF="soma-default:${NAME}-${SUFFIX}"
ENTRY="${W}/store/ref-$(printf '%s' "${REF}" | sha256sum | cut -d' ' -f1)"
"${W}/in/capture_snapshot" --check-jail
mkdir -p "${W}/store"
rm -r --one-file-system "${ENTRY}" 2>/dev/null || true

EXTRA_ARGS=()
PERSIST_ENV="${SOMA_PREPARE_PERSISTENCE:-}"
if (( EXTRA_VOLUMES > 0 )); then
    # Extra data-volume slots (7..10, /dev/vdd..vdg) sit after slot 6 (/dev/vdc), so persistence
    # must be enabled when preparing extra volumes.
    PERSIST_ENV=1
    EXTRA_ARGS=(--extra-volumes "${EXTRA_VOLUMES}")
fi

echo "start $(date -u +%T) ${REF} entry=${ENTRY} extra_volumes=${EXTRA_VOLUMES}"
SOMA_PREPARE_VCPUS=8 SOMA_PREPARE_NETWORK=public_internet SOMA_PREPARE_CEILING_MIB=16384 \
    SOMA_PREPARE_PERSISTENCE="${PERSIST_ENV}" SOMA_PREPARE_EXTRA_VOLUMES="${EXTRA_VOLUMES}" \
    ionice -c3 nice -n19 "${W}/in/prepare_generation" "${EXTRA_ARGS[@]}" "${REF}" "${W}/oci" \
    "${W}/in/vmlinux-soma-v1" "${W}/in/config-x86_64-soma-v1" "${W}/in/soma-guest-agent.pinned" \
    "${FS_TOOLS}/erofs" "${FS_TOOLS}/e2fsprogs" "${ENTRY}" 2048 "${DISK}"
echo "prepared $(date -u +%T)"
ionice -c3 nice -n19 "${W}/in/capture_snapshot" "${ENTRY}" 2048 2>&1 | tail -5 | cut -c1-200
echo "captured $(date -u +%T)"
cat "${ENTRY}/generation.id"
echo
