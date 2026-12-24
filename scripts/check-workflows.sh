#!/usr/bin/env bash

set -euo pipefail
shopt -s nullglob

# The tree whose workflows are checked. The contract test points this at a copy it has changed.
REPO_ROOT="${SOMA_WORKFLOW_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)}"
readonly REPO_ROOT
readonly USES_PATTERN='uses:[[:space:]]*([^[:space:]#]+)'
readonly ACTION_PATTERN='^[^@]+@[0-9a-f]{40}$'
readonly CONTAINER_PATTERN='^docker://[^@]+@sha256:[0-9a-f]{64}$'

cd "${REPO_ROOT}"

workflow_files=(.github/workflows/*.yml .github/workflows/*.yaml)
if (( ${#workflow_files[@]} == 0 )); then
    printf 'no GitHub Actions workflows found\n' >&2
    exit 1
fi

failed=0
checkout_count=0
credential_count=0

for workflow in "${workflow_files[@]}"; do
    if ! grep -q '^permissions:' "$workflow"; then
        printf '%s must declare top-level permissions\n' "$workflow" >&2
        failed=1
    fi

    if grep -n -E '^[[:space:]]*pull_request_target:|permissions:[[:space:]]*write-all|persist-credentials:[[:space:]]*true|secrets:[[:space:]]*inherit' "$workflow"; then
        printf '%s contains a forbidden workflow privilege pattern\n' "$workflow" >&2
        failed=1
    fi

    if grep -n -E '(curl|wget)[^|]*\|[[:space:]]*(bash|sh)' "$workflow"; then
        printf '%s pipes a network response into a shell\n' "$workflow" >&2
        failed=1
    fi

    line_number=0
    while IFS= read -r line || [[ -n "$line" ]]; do
        line_number=$((line_number + 1))

        if [[ "$line" =~ $USES_PATTERN ]]; then
            target="${BASH_REMATCH[1]}"
            target="${target#\"}"
            target="${target%\"}"
            target="${target#\'}"
            target="${target%\'}"

            if [[ "$target" == ./* ]]; then
                continue
            fi

            if [[ "$target" == docker://* ]]; then
                if [[ ! "$target" =~ $CONTAINER_PATTERN ]]; then
                    printf '%s:%s container reference is not pinned by digest: %s\n' \
                        "$workflow" "$line_number" "$target" >&2
                    failed=1
                fi
            elif [[ ! "$target" =~ $ACTION_PATTERN ]]; then
                printf '%s:%s action is not pinned to a 40-character commit SHA: %s\n' \
                    "$workflow" "$line_number" "$target" >&2
                failed=1
            fi

            if [[ "$target" == actions/checkout@* ]]; then
                checkout_count=$((checkout_count + 1))
            fi
        fi

        if [[ "$line" =~ persist-credentials:[[:space:]]*false ]]; then
            credential_count=$((credential_count + 1))
        fi
    done < "$workflow"
done

if (( checkout_count != credential_count )); then
    printf 'each checkout step must set persist-credentials to false: %s checkout steps, %s settings\n' \
        "$checkout_count" "$credential_count" >&2
    failed=1
fi

# A gate that reads a path has to run when that path changes, or the change that breaks it lands
# unchecked. The path has to be an entry of the `paths` list of the named trigger under `on`: one
# listed under another trigger, under `paths-ignore`, or in a job does not start the workflow.
# A list that also holds a negated entry is refused whatever it negates: a later `!kernel/**`
# takes the path out again, and telling which negations overlap a required path means matching
# globs the way the service does.
require_trigger_path() {
    local workflow="$1" trigger="$2" path="$3" status=0
    awk -v trigger="  ${trigger}:" -v entry="      - ${path}" '
        /^[^ #]/ { in_on = ($0 == "on:"); in_trigger = 0; in_paths = 0; next }
        in_on && /^  [^ #]/ { in_trigger = ($0 == trigger); in_paths = 0; next }
        in_trigger && /^    [^ #]/ { in_paths = ($0 == "    paths:"); next }
        in_paths && $0 == entry { found = 1 }
        in_paths && /^ *- *["\047]?!/ { negated = 1 }
        END { exit negated ? 3 : !found }
    ' "$workflow" || status=$?
    case "$status" in
        0) ;;
        3)
            printf '%s negates a path in the paths of its %s trigger, which must list %s\n' \
                "$workflow" "$trigger" "$path" >&2
            failed=1
            ;;
        *)
            printf '%s must list %s in the paths of its %s trigger\n' "$workflow" "$path" "$trigger" >&2
            failed=1
            ;;
    esac
}

# scripts/check.sh runs the kernel configuration gates, so the pull request and the push both count.
require_trigger_path .github/workflows/ci.yml pull_request 'kernel/**'
require_trigger_path .github/workflows/ci.yml push 'kernel/**'
# Only the push to main reaches the job that runs the end to end check on real KVM, and that job
# builds what it boots from the crates, the kernel tree and the scripts of the checkout.
for path in 'crates/**' 'kernel/**' 'scripts/**' Cargo.lock Cargo.toml rust-toolchain.toml; do
    require_trigger_path .github/workflows/rl-workload.yml push "$path"
done

# Every one of those pushes starts the workflow, so a run for main that a later push could cancel
# would lose its KVM job, or the release of a workload change, to the next source push.
if ! grep -qxF "  cancel-in-progress: \${{ github.event_name == 'pull_request' }}" \
    .github/workflows/rl-workload.yml; then
    printf '%s must cancel a superseded run for a pull request only\n' \
        .github/workflows/rl-workload.yml >&2
    failed=1
fi
# The archive job reads the history, and the default checkout has one commit.
if ! awk '
    /^  [^ #]/ { in_archive = ($0 == "  archive:") }
    in_archive && /^ +fetch-depth: 0$/ { found = 1 }
    END { exit !found }' .github/workflows/rl-workload.yml; then
    printf '%s must check out the whole history in its archive job\n' \
        .github/workflows/rl-workload.yml >&2
    failed=1
fi
# The step that saves the image pipes it into the archive, and only a step that names bash runs with
# pipefail: without it a save that failed releases a cut archive with a checksum that matches.
if ! awk '
    /^      - / { named = 0 }
    /^        shell: bash$/ { named = 1 }
    /docker save .*\|/ && !named { wrong = 1 }
    END { exit wrong }' .github/workflows/rl-workload.yml; then
    printf '%s must name bash as the shell, before run, of the step that saves the image\n' \
        .github/workflows/rl-workload.yml >&2
    failed=1
fi
# A release GitHub refuses must not stop the KVM job. That job needs the image job alone, which
# needs nothing, so it is enough that the release is made in neither of them.
if ! awk '
    /^  [^ #]/ { job = $1 }
    job == "kvm:" && $0 == "    needs: image" { needs_image = 1 }
    job == "image:" && /^    needs:/ { wrong = 1 }
    (job == "kvm:" || job == "image:") && /gh release|contents: write/ { wrong = 1 }
    END { exit wrong || !needs_image }' .github/workflows/rl-workload.yml; then
    printf '%s must publish its release in a job the kvm job does not need\n' \
        .github/workflows/rl-workload.yml >&2
    failed=1
fi

if (( failed != 0 )); then
    exit 1
fi

printf 'workflow policy checks passed\n'
