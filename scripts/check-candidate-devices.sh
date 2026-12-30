#!/usr/bin/env bash
#
# Refuses to let a new sized Generation entry be installed unless its machine has the same device list as an
# entry that is already serving: same virtio_mmio devices on the kernel command line, soma.net=eth0 present,
# same snapshot state size class. A Generation prepared without SOMA_PREPARE_NETWORK=public_internet has no
# network device and soma-api rejects it with an opaque workload_rejected.
#
# Usage:
#   check-candidate-devices.sh [--allow-extra-volumes=<0..=4>] <new-entry-dir> <serving-entry-dir>
#
# When upgrading a serving entry to carry N extra data-volume slots (SOMA_PREPARE_EXTRA_VOLUMES=N),
# pass --allow-extra-volumes=N (or SOMA_ALLOW_EXTRA_VOLUMES=N). The diff is then allowed to contain
# strictly the expected virtio_mmio extra-volume slots (7..7+N-1, plus slot 6 /dev/vdc when upgrading
# from a non-persistent entry) and soma.extra_volumes=N; any other device drift still fails.
set -euo pipefail

ALLOW_EXTRA="${SOMA_ALLOW_EXTRA_VOLUMES:-0}"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --allow-extra-volumes=*)
            ALLOW_EXTRA="${1#*=}"
            shift
            ;;
        --allow-extra-volumes)
            ALLOW_EXTRA="${2:?missing value for --allow-extra-volumes}"
            shift 2
            ;;
        --)
            shift
            break
            ;;
        -*)
            echo "unknown option: $1" >&2
            exit 2
            ;;
        *)
            break
            ;;
    esac
done

if [[ ! "${ALLOW_EXTRA}" =~ ^[0-4]$ ]]; then
    echo "allow-extra-volumes must be 0..=4, got '${ALLOW_EXTRA}'" >&2
    exit 2
fi

NEW="${1:?new entry dir}"
OLD="${2:?serving entry dir}"

cmdline() {
    tr -c '[:print:]' '\n' <"$1/candidate.somacan" | grep -o 'console=ttyS0.*' | head -1
}
devices() {
    printf '%s\n' "$1" | tr ' ' '\n' \
        | grep -E '^(virtio_mmio\.device=|soma\.net=|soma\.volume=|soma\.extra_volumes=)' \
        | sort
}

file_size() {
    stat -c %s "$1" 2>/dev/null || stat -f %z "$1"
}

expected_devices() {
    local old_line="$1"
    local new_line="$2"
    local allow="$3"
    local extra_slots=(
        "virtio_mmio.device=4K@0xd0007000:12:7"
        "virtio_mmio.device=4K@0xd0008000:13:8"
        "virtio_mmio.device=4K@0xd0009000:14:9"
        "virtio_mmio.device=4K@0xd000a000:15:10"
    )
    {
        devices "${old_line}" | grep -v '^soma\.extra_volumes=' || true
        if (( allow > 0 )); then
            if ! grep -q 'virtio_mmio\.device=4K@0xd0006000:11:6' <<<"${old_line}" \
                && grep -q 'soma\.volume=/dev/vdc' <<<"${new_line}"; then
                printf '%s\n' "virtio_mmio.device=4K@0xd0006000:11:6"
                printf '%s\n' "soma.volume=/dev/vdc"
            fi
            for (( i = 0; i < allow; i++ )); do
                printf '%s\n' "${extra_slots[i]}"
            done
            printf 'soma.extra_volumes=%s\n' "${allow}"
        else
            devices "${old_line}" | grep '^soma\.extra_volumes=' || true
        fi
    } | sort -u
}

new_line="$(cmdline "${NEW}")"
old_line="$(cmdline "${OLD}")"
[[ -n "${new_line}" && -n "${old_line}" ]] || { echo "no kernel command line in a candidate" >&2; exit 1; }

if (( ALLOW_EXTRA > 0 )); then
    grep -q "soma.extra_volumes=${ALLOW_EXTRA}" <<<"${new_line}" || {
        echo "expected soma.extra_volumes=${ALLOW_EXTRA} in the new entry" >&2
        exit 1
    }
fi

if ! diff <(expected_devices "${old_line}" "${new_line}" "${ALLOW_EXTRA}") <(devices "${new_line}") >/dev/null; then
    echo "DEVICE LIST DIFFERS from the serving entry:" >&2
    diff <(expected_devices "${old_line}" "${new_line}" "${ALLOW_EXTRA}") <(devices "${new_line}") >&2 || true
    exit 1
fi
grep -q 'soma.net=eth0' <<<"${new_line}" || { echo "no network device (soma.net=eth0) in the new entry" >&2; exit 1; }

old_state="$(file_size "${OLD}/snapshot/state.somasnap")"
new_state="$(file_size "${NEW}/snapshot/state.somasnap")"
# The state file holds the device and vCPU state: a very different size means a different machine shape.
if (( new_state * 2 < old_state || new_state > old_state * 2 )); then
    echo "snapshot state size ${new_state} vs serving ${old_state}: different machine shape" >&2
    exit 1
fi
echo "ok: device list and state size match the serving entry (allow_extra_volumes=${ALLOW_EXTRA})"
