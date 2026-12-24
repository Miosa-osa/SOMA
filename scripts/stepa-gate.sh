#!/usr/bin/env bash
#
# Local variables expand HERE, on the client, on purpose. A command substitution meant for the
# target is written \$( ) here and reaches it as $( ): the ssh helpers quote the command for the jump
# host's shell, without which a $( ) is expanded on the JUMP host and never reaches the target.
# shellcheck disable=SC2029,SC2016
#
# Runs the ADR 0053 Step A gate sequence and files its evidence in the report directory. Every
# host action goes over ssh through the jump host.
#
# It names no host of its own. The operator says which host the gates run on, which one builds, and
# which hosts neither may ever be, and it refuses to start until all of them are given:
#   SOMA_JUMP             the ssh alias of the jump host
#   SOMA_GATE_HOST        the host the gates run on, with an encrypted data mount for the volume
#   SOMA_BUILD_HOST       the host that holds the build tree, where the recapture compiles
#   SOMA_PROTECTED_HOSTS  the hosts that serve customers, separated by spaces
#
# The stages, and why they are in this order:
#   0. preflight on the gate host, which refuses unless the installed bundle carries the two changes the
#      sequence depends on: SOMA #2146, without which the drop-in kills the machine subtree on a
#      stop, so a gate that restarts soma-api measures nothing; and SOMA #2154, without which
#      soma-hostd is not installed and there is no volume store at all. It also refuses a daemon
#      with no socket or no host key, and an API whose environment has no SOMA_HOSTD_SOCKET.
#   1. recapture a persistent Generation. This runs on the build host, not on the gate host, because the
#      tools take an OCI layout, the built kernel and the guest agent, which live only in the
#      build tree: `scripts/prepare-generation.sh` with SOMA_PREPARE_PERSISTENCE=1, then
#      `capture_snapshot`. Skip it with --skip-recapture when the entry already exists.
#   2. carry that entry into the gate host's store and install it with `install-host.sh generations`.
#   3. attach a volume by hand, then create the sandbox naming the reference and the volume. The
#      hand attach is what makes the gates runnable before the control plane's own attach exists.
#   4. the three gate tests of spec section 16, through scripts/persistence-gate.sh with an adapter
#      this file generates, and the report beside them.
#
# Usage:
#   scripts/stepa-gate.sh --report-dir DIR [--gate N] [--skip-recapture] [--reference REF]
#                         [--instance ID] [--volume ID] [--build-host NAME]
#                         [--image-source skopeo-SOURCE] [--image-archive PATH]
#
# The sequence refuses, rather than guessing: a reference the store already holds (two entries
# under one reference make `prepared::find` report Ambiguous, and then nothing resolves), a tenant
# that is not the QA tenant, and a protected host name.

set -euo pipefail

JUMP="${SOMA_JUMP:-}"
HOST="${SOMA_GATE_HOST:-}"
BUILD="${SOMA_BUILD_HOST:-}"
read -r -a PROTECTED <<<"${SOMA_PROTECTED_HOSTS:-}"
BUILD_TREE="${SOMA_BUILD_TREE:-/srv/miosa/build/soma-persist}"
# The reference names the ENTRY, not an image to pull, so the recapture needs the image it is built
# from named separately. It is exported with `docker save` rather than read from the docker daemon
# through skopeo: skopeo 1.13.3 speaks client API 1.41 and Docker 29 refuses anything below 1.44
# ("client version 1.41 is too old"), while a docker archive needs no daemon API at all.
IMAGE_NAME="${SOMA_GATE_IMAGE_NAME:-soma-browser-default:2}"
IMAGE_ARCHIVE="${SOMA_GATE_IMAGE_ARCHIVE:-${BUILD_TREE}/soma-browser-default-2.tar}"
IMAGE_SOURCE="${SOMA_GATE_IMAGE_SOURCE:-}"
FS_TOOLS="${SOMA_GATE_FS_TOOLS:-/srv/soma/fs-tools}"
INPUT="${SOMA_INPUT:-/srv/miosa/soma-any-size-install}"
URL="${SOMA_GATE_URL:-127.0.0.1:18787}"
TENANT="${SOMA_GATE_TENANT:-step-a-cert}"
REFERENCE="${SOMA_GATE_REFERENCE:-soma-default:G10-stepa}"
TOOLS="${SOMA_GATE_TOOLS:-/srv/soma/stepa-tools}"
# The one shape: the recapture boots it, and the create and the adapter's restart ask for it.
SHAPE_VCPUS=8
SHAPE_MIB=2048
SHAPE_DISK=10240
SHAPE="{\"vcpu_count\":${SHAPE_VCPUS},\"memory_mib\":${SHAPE_MIB},\"storage_mib\":${SHAPE_DISK}"
SHAPE+=',"capabilities":{"network":{"profile":{"mode":"disabled"},"guest_addresses":{"ipv4":{"mode":"disabled"},"ipv6":{"mode":"disabled"}},"proxy":{"mode":"disabled"},"egress":"denied","dns":{"mode":"denied"},"published_ports":[]}}}'
GATE=0
SKIP_RECAPTURE=0
INSTANCE=""
VOLUME=""
REPORT_DIR=""

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
readonly SCRIPT_DIR
# shellcheck source=scripts/stepa-gate/report.sh
source "${SCRIPT_DIR}/stepa-gate/report.sh"

die() { printf 'stepa-gate: %s\n' "$1" >&2; exit 2; }
say() { printf '\n==> %s\n' "$1"; }

while [[ $# -gt 0 ]]; do
    case "$1" in
        --gate) GATE="${2:-}"; shift 2 ;;
        --skip-recapture) SKIP_RECAPTURE=1; shift ;;
        --reference) REFERENCE="${2:-}"; shift 2 ;;
        --report-dir) REPORT_DIR="${2:-}"; shift 2 ;;
        --instance) INSTANCE="${2:-}"; shift 2 ;;
        --volume) VOLUME="${2:-}"; shift 2 ;;
        --build-host) BUILD="${2:-}"; shift 2 ;;
        --image-source) IMAGE_SOURCE="${2:-}"; shift 2 ;;
        --image-archive) IMAGE_ARCHIVE="${2:-}"; shift 2 ;;
        -h|--help) sed -n '8,42p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done
[[ "${GATE}" =~ ^[0-3]$ ]] || die "--gate must be 0, 1, 2 or 3"
[[ "${TENANT}" == "step-a-cert" ]] || die "these gates run on the QA tenant only, not ${TENANT}"
[[ -n "${JUMP}" && -n "${HOST}" ]] || die "set SOMA_JUMP and SOMA_GATE_HOST; neither has a default"
[[ -n "${BUILD}" ]] || die "set SOMA_BUILD_HOST or pass --build-host; it has no default"
(( ${#PROTECTED[@]} > 0 )) || die "set SOMA_PROTECTED_HOSTS to the hosts this must never touch"
for name in "${PROTECTED[@]}"; do
    [[ "${HOST%%.*}" != "${name%%.*}" ]] || die "the gate host ${HOST} is a protected production host"
    [[ "${BUILD%%.*}" != "${name%%.*}" ]] || die "the build host ${BUILD} is a protected production host"
done
[[ -d "${REPORT_DIR}" ]] || die "no report directory '${REPORT_DIR}'; pass an existing one with --report-dir"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
EVIDENCE="${REPORT_DIR}/stepa-gate-${STAMP}"

# The jump host carries every host command; two ssh hops, one command each. The command is quoted
# with `printf %q` so the jump host's shell passes it through verbatim: an unquoted $( ) in the text
# would be expanded there, on the jump host and against the jump host's filesystem, and the target
# would never see it.
on_host() { ssh "${JUMP}" "sudo -n ssh -o BatchMode=yes root@${HOST} $(printf '%q' "$1")"; }
on_build() { ssh "${JUMP}" "sudo -n ssh -o BatchMode=yes root@${BUILD} $(printf '%q' "$1")"; }
# One value out of the API's effective environment: its running process's own (unit, drop-ins and EnvironmentFile together).
api_env() {
    on_host "p=\$(systemctl show soma-api -p MainPID --value); tr '\0' '\n' < /proc/\${p}/environ | sed -n 's/^$1=//p'" \
        | tr -d '\r' | head -1
}
# One HTTP call to the host's own soma-api, with the JSON body on stdin.
api() {
    local method="$1" path="$2"
    ssh "${JUMP}" "sudo -n ssh -o BatchMode=yes root@${HOST} 'curl -sS -m 300 -w \"\\\\n%{http_code}\" -H \"x-soma-tenant: ${TENANT}\" -H \"content-type: application/json\" -X ${method} --data-binary @- http://${URL}${path}'"
}

# ---------------------------------------------------------------- 0. preflight

say "preflight on ${HOST}"
on_host "test -f ${INPUT}/install-host.sh" || die "no ${INPUT}/install-host.sh: push the bundle first"
on_host "grep -q '^cmd_hostd()' ${INPUT}/install-host.sh" \
    || die "the installed bundle predates SOMA #2154: it has no hostd step, so there is no volume store"
# The installed drop-in is what can kill a machine, not the installer's text: the installer names
# cgroup.kill in the assertion that checks for it, so grepping the script refuses a correct bundle.
on_host "test -f /etc/systemd/system/soma-api.service.d/60-soma-live-cgroup.conf" \
    || die "no soma-live drop-in on ${HOST}: the cgroup step has not run there"
on_host "grep -l cgroup.kill /etc/systemd/system/soma-api.service.d/*.conf 2>/dev/null && exit 1 || exit 0" \
    || die "an installed drop-in kills the machine subtree on a stop: SOMA #2146 is not applied on ${HOST}"
on_host "systemctl is-active --quiet soma-hostd.service" || die "soma-hostd is not running"
on_host "test -S /run/soma-hostd/allocator.sock" || die "soma-hostd has no control socket"
# The key path is the host's own: the installer writes it into hostd.env from the encrypted data
# mount it detects.
KEY_FILE="$(on_host "sed -n 's/^SOMA_HOSTD_VOLUME_KEY_FILE=//p' /etc/soma/hostd.env" | tr -d '\r' | head -1)"
[[ -n "${KEY_FILE}" ]] || die "${HOST} has no SOMA_HOSTD_VOLUME_KEY_FILE in /etc/soma/hostd.env"
on_host "test \"\$(stat -c %s ${KEY_FILE})\" = 32" || die "the host key at ${KEY_FILE} is missing or not 32 bytes"
on_host "systemctl show soma-api -p Environment --value | grep -q SOMA_HOSTD_SOCKET" \
    || die "the API has no SOMA_HOSTD_SOCKET in its environment: restart soma-api first"
say "preflight ok"

# The store the API reads Generations from, asked of the API's own environment rather than of a file
# that may not exist.
STORE="$(api_env SOMA_GENERATION_STORE)"
[[ -n "${STORE}" ]] || die "the API has no SOMA_GENERATION_STORE in its environment"
ENTRY="ref-$(printf %s "${REFERENCE}" | shasum -a 256 | cut -d' ' -f1)"

# ---------------------------------------------------------------- 1. recapture

if [[ "${SKIP_RECAPTURE}" == 0 ]]; then
    say "recapture prerequisites on ${BUILD}"
    if [[ -z "${IMAGE_SOURCE}" ]]; then
        on_build "test -s ${IMAGE_ARCHIVE}" || on_build "docker save ${IMAGE_NAME} -o ${IMAGE_ARCHIVE}" \
            || die "${BUILD} carries no ${IMAGE_NAME} to export (docker save failed there)"
        IMAGE_SOURCE="docker-archive:${IMAGE_ARCHIVE}"
    fi
    on_build "ls ${BUILD_TREE}/step-a-src/kernel/out/vmlinux-* >/dev/null 2>&1" \
        || die "no built kernel under ${BUILD_TREE}/step-a-src/kernel/out on ${BUILD} (run kernel/build.sh)"
    on_build "test -d ${FS_TOOLS}/erofs && test -d ${FS_TOOLS}/e2fsprogs" \
        || die "no filesystem tools in ${FS_TOOLS} on ${BUILD} (run scripts/build-fs-tools.sh)"
    on_build "test -x ${BUILD_TREE}/step-a-src/target/x86_64-unknown-linux-musl/release/soma-guest-agent" \
        || die "no static guest agent on ${BUILD} (run scripts/build-guest-agent.sh)"
    say "recapturing a persistent Generation as ${REFERENCE} on ${BUILD}"
    on_host "test ! -e ${STORE}/${ENTRY}" \
        || die "${HOST}'s store already holds ${REFERENCE}; pick another --reference"
    on_build "test -d ${BUILD_TREE}/step-a-src" \
        || die "no ${BUILD_TREE}/step-a-src on ${BUILD}: the recapture needs the build tree"
    # The next command captures the entry, so it is accepted without a snapshot until then.
    on_build "cd ${BUILD_TREE}/step-a-src && SOMA_ALLOW_COLD_BOOT_ENTRY=1 SOMA_PREPARE_PERSISTENCE=1 SOMA_PREPARE_VCPUS=${SHAPE_VCPUS} SOMA_IMAGE_SOURCE=${IMAGE_SOURCE} scripts/prepare-generation.sh ${REFERENCE} /srv/soma/stepa-prepared ${FS_TOOLS} ${SHAPE_MIB} ${SHAPE_DISK}" \
        || die "the recapture failed; the tool's output above is the reason"
    on_build "cd ${BUILD_TREE}/step-a-src && ./target/release/examples/capture_snapshot /srv/soma/stepa-prepared/ref-\$(printf %s '${REFERENCE}' | sha256sum | cut -d' ' -f1) ${SHAPE_MIB}" \
        || die "the capture failed; a Generation with no snapshot refuses to launch"
    say "recaptured and captured"
fi

# ---------------------------------------------------------------- 2. deliver the entry

say "delivering the entry to ${HOST}'s store"
STAGING="${SOMA_GATE_STAGING:-${INPUT}/stepa-sequence}"
# A probe meant to miss, and under `set -e` a failing substitution ends the script silently.
STORE_REF="$(on_host "cat ${STORE}/${ENTRY}/reference 2>/dev/null || true" | tr -d '\r')"
if [[ "${STORE_REF}" != "${REFERENCE}" ]]; then
    # The carry runs ON the jump host, so the bytes go host to host. Driven from here every byte
    # crosses the workstation twice: measured at about 26 MB/min that way, hours rather than minutes.
    # Compressed on the wire: an entry measures 41 GB of real data here, minutes compressed.
    # A root of its own: the installer walks generations/ref-*/ and verifies every entry it finds,
    # so a host holding other sets would pay for each, and a slow set would block this gate.
    # pipefail, because the manifest is made from what arrived: files the sending tar could not read
    # would be missing from both.
    ssh "${JUMP}" "sudo -n bash -o pipefail -c 'ssh -o BatchMode=yes root@${BUILD} \"tar --sparse -C /srv/soma/stepa-prepared -czf - ${ENTRY}\" | ssh -o BatchMode=yes root@${HOST} \"rm -rf ${STAGING}/generations/${ENTRY} && mkdir -p ${STAGING}/generations && tar -xzf - -C ${STAGING}/generations\"'" \
        || die "could not carry ${ENTRY} to ${HOST}"
    # The installer verifies every file against the manifest beside the set, the same one
    # push-to-host.sh writes; a hand-carried entry has to carry it too or the step refuses.
    on_host "cd ${STAGING}/generations/${ENTRY} && find . -type f -print0 | sort -z | xargs -0 sha256sum > ${STAGING}/generations/${ENTRY}.sha256" \
        || die "could not write the manifest for ${ENTRY} on ${HOST}"
    on_host "cp -a ${INPUT}/install-host.sh ${STAGING}/ && SOMA_INPUT=${STAGING} bash ${STAGING}/install-host.sh generations" \
        || die "install-host.sh generations refused"
fi
on_host "test -f ${STORE}/${ENTRY}/reference" \
    || die "${ENTRY} is not in ${HOST}'s store"
say "the store holds ${REFERENCE}"

# ---------------------------------------------------------------- 3. attach and create

GENERATION="$(on_host "cat ${STORE}/${ENTRY}/generation.id 2>/dev/null || true" | tr -d '\r')"
# The entry publishes the identity with its algorithm, and the API parses a bare 64-hex one.
GENERATION="${GENERATION#sha256:}"
[[ "${GENERATION}" =~ ^[0-9a-f]{64}$ ]] || die "could not read the Generation id (got '${GENERATION}')"
[[ -n "${VOLUME}" ]] || VOLUME="$(on_host 'openssl rand -hex 16' | tr -d '\r')"
[[ -n "${INSTANCE}" ]] || INSTANCE="$(on_host 'uuidgen | tr -d - | tr "A-F" "a-f"' | tr -d '\r')"
[[ "${VOLUME}" =~ ^[0-9a-f]{32}$ ]] || die "--volume must be 32 lowercase hex"
[[ "${INSTANCE}" =~ ^[0-9a-f]{32}$ ]] || die "--instance must be 32 lowercase hex"

say "attaching volume ${VOLUME} to instance ${INSTANCE}"
ATTACH="$(printf '{"operation_id":"%s","instance_id":"%s","volume_id":"%s","request_fingerprint":"%s","size_class_gib":%s,"generation_id":"%s","tenant":"%s"}' \
    "$(on_host 'openssl rand -hex 16' | tr -d '\r')" "${INSTANCE}" "${VOLUME}" \
    "$(on_host 'openssl rand -hex 32' | tr -d '\r')" "$((SHAPE_DISK / 1024))" "${GENERATION}" "${TENANT}" | api POST /v1/volumes/attach)"
printf '%s\n' "${ATTACH}" | sed '$d' >"${EVIDENCE}.attach.json"
[[ "$(printf '%s' "${ATTACH}" | tail -1)" == "200" ]] || die "the attach was refused: $(printf '%s' "${ATTACH}" | sed '$d' | head -c 300)"
say "volume attached"

say "creating the persistent sandbox"
CREATE="$(printf '{"image":"%s","instance_id":"%s","operation_id":"%s","volume_id":"%s","shape":%s}' \
    "${REFERENCE}" "${INSTANCE}" "$(on_host 'openssl rand -hex 32' | tr -d '\r')" "${VOLUME}" "${SHAPE}" | api POST /v1/sandboxes)"
printf '%s\n' "${CREATE}" | sed '$d' >"${EVIDENCE}.create.json"
CODE="$(printf '%s' "${CREATE}" | tail -1)"
[[ "${CODE}" == "200" || "${CODE}" == "201" ]] || die "the create was refused with http ${CODE}: $(printf '%s' "${CREATE}" | sed '$d' | head -c 300)"
say "sandbox ${INSTANCE} created with volume ${VOLUME}"

# ---------------------------------------------------------------- 4. the gates

HELPER="${EVIDENCE}.adapter.sh"
cat >"${HELPER}" <<ADAPTER
#!/usr/bin/env bash
# The adapter the gate harness calls. Every call is a public soma-api request on ${HOST}, through
# the jump host; the helper below builds the JSON on the host so nothing is quoted twice.
set -euo pipefail
JUMP="${JUMP}"; HOST="${HOST}"; TOOLS="${TOOLS}"; TENANT="${TENANT}"; REFERENCE="${REFERENCE}"; VOLUME="${VOLUME}"
SHAPE='${SHAPE}'
case "\$1" in
    write) printf '%s' "\$4" | ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} '\${TOOLS}/stepa-api.sh write-stdin \$2 \$3'" ;;
    read)  ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} '\${TOOLS}/stepa-api.sh read \$2 \$3'" ;;
    exec)  printf '%s' "\$3" | ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} '\${TOOLS}/stepa-api.sh exec-stdin \$2'" ;;
    stop)  ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} '\${TOOLS}/stepa-api.sh delete \$2'" ;;
    # On stdin: the host's shell would expand the braces of a shape given as an argument.
    start) printf '%s' "\${SHAPE}" | ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} '\${TOOLS}/stepa-api.sh create-stdin \$2 \${REFERENCE} \${VOLUME}'" ;;
    boot-id) ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=5 root@\${HOST} 'cat /proc/sys/kernel/random/boot_id'" ;;
    api-id) ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} 'systemctl show soma-api.service -p InvocationID --value'" ;;
    # Of the process that serves, not of the bundle: the bundle on disk may not be what was started.
    runtime-digest) ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} 'sha256sum /proc/\\\$(systemctl show soma-api -p MainPID --value)/exe'" | cut -d' ' -f1 ;;
    reboot) before="\$("\$0" boot-id "\$2")"
            # A reboot that works can cut this connection, so its status decides nothing: the
            # boot id does. The host answers with the old one while it is still going down.
            ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes -o ServerAliveInterval=5 root@\${HOST} 'systemctl reboot'" >/dev/null \
                || printf 'the reboot request exited %s\n' "\$?" >&2
            after=""
            for _ in {1..120}; do
                sleep 5
                after="\$("\$0" boot-id "\$2" 2>/dev/null)" || after=""
                [[ -z "\${after}" || "\${after}" == "\${before}" ]] || break
            done
            [[ -n "\${after}" && "\${after}" != "\${before}" ]] \
                || { printf '%s did not come back under another boot id than %s\n' "\${HOST}" "\${before}" >&2; exit 1; }
            ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} 'systemctl is-system-running --wait'" >/dev/null ;;
    api-restart) ssh "\${JUMP}" "sudo -n ssh -o BatchMode=yes root@\${HOST} 'systemctl restart soma-api.service && systemctl is-active --wait soma-api.service'" >/dev/null ;;
    *) printf 'unknown adapter call %s\n' "\$1" >&2; exit 2 ;;
esac
ADAPTER
chmod 0755 "${HELPER}"

ssh "${JUMP}" "sudo -n ssh -o BatchMode=yes root@${HOST} 'mkdir -p ${TOOLS} && cat > ${TOOLS}/stepa-api.sh && chmod 0755 ${TOOLS}/stepa-api.sh'" <"${SCRIPT_DIR}/stepa-gate/host-api.sh" \
    || die "could not place the API helper on ${HOST}"

say "running the gate harness"
# The harness asks again after the gates, which restart the service, and is red on another answer.
RUNTIME_DIGEST="$("${HELPER}" runtime-digest "${HOST}")" || RUNTIME_DIGEST=""
[[ "${RUNTIME_DIGEST}" =~ ^[0-9a-f]{64}$ ]] || die "could not hash the running soma-api on ${HOST}"
status=0
gate_and_report "${SCRIPT_DIR}/persistence-gate.sh" --adapter "${HELPER}" --sandbox "${INSTANCE}" \
    --runtime-digest "${RUNTIME_DIGEST}" \
    --host "${HOST}" --gate "${GATE}" --evidence "${EVIDENCE}" || status=$?
say "report written to ${EVIDENCE}.md"
exit "${status}"
