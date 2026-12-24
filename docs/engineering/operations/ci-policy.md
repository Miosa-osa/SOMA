# Continuous integration execution policy

SOMA uses the cheapest workflow that can answer each engineering question honestly.
Routine GitHub-hosted jobs validate source correctness and portability contracts.
They do not substitute for real KVM execution, production admission, or performance evidence.

## Trigger map

| Change or event | Workflow | Purpose |
| --- | --- | --- |
| Rust, benchmark, kernel, or script change on a pull request or `main` | CI | Full Ubuntu 24.04 correctness plus Linux ARM64 compile-check |
| FrozenLake workload change on a pull request or `main`, or a change to `crates/**`, `kernel/**`, `scripts/**`, `Cargo.toml`, `Cargo.lock` or `rust-toolchain.toml` on `main` | RL workload | Build and verify the FrozenLake image, and on a push to `main` publish the image archive and run the end-to-end check on the KVM runner |
| Crate, workspace manifest, lock file, toolchain file or fuzz target change on a pull request, weekly schedule or manual request | Fuzz | Build every fuzz target and run each for 30 seconds, or 300 seconds on the weekly run, looking for a panic or a failed assertion; it is not a coverage claim |
| Markdown or claim-ledger change on a pull request or `main` | Documentation policy | Fast architecture, forbidden-dash, and claim-ledger validation |
| Rust, benchmark, or script change on a pull request or `main` | Portability | macOS ARM64 portable profile, Intel macOS compile-check, Windows x86_64 portable client with lint, tests, and rustdoc, Windows ARM64 compile-check, native Linux ARM64 lint and tests, and the Ubuntu 26.04 Linux profile |
| Weekly schedule or manual request | Portability | Detect runner image and upstream drift on the same matrix even without repository changes |
| Dependency, toolchain, workflow-policy, or security-script change | Security and dependencies | Supply-chain, advisory, license, workflow, spelling, and secret policy |
| Weekly schedule or manual request | Security and dependencies | Detect upstream advisories and policy drift even without repository changes |
| Version tag or manual request | KVM smoke | Exercise the real KVM path on the isolated self-hosted runner |
| Version tag or manual request | Release bundle | Validate and package source and native client artifacts |

The `kernel/**` path was added to the CI triggers after a review found that the kernel gates in `scripts/check.sh` did not run on the change that would break them.
The source paths start the RL workload workflow on a push to `main` only, because its KVM job is the only run of the end-to-end check on real KVM and it runs there alone; they are not pull request triggers, where only the image job runs and would prove nothing about them.
That job builds the runtime, the guest agent and the kernel from the checkout with the scripts, which is why the crates, the kernel tree, the scripts and the workspace manifests are all listed.
Every push to `main` that starts the workflow rebuilds the FrozenLake image and pushes it to the registry as `ghcr.io/miosa-osa/soma-rl-frozenlake:<commit>`, moving the `main` tag to it, because the KVM job pulls the image of its own commit from the registry by digest.
A source push therefore adds one image tag to the registry whether or not the workload changed.
The image archive is a prerelease named for the last commit that changed `workloads/rl-frozenlake` or the workflow file, which `scripts/rl-workload-release-commit.sh` reads from the history.
A run that finds that prerelease already published makes none, so a push that left the workload alone publishes no archive of its own, and it publishes the one that is owed when the run of the workload push never reached that job.
The archive holds the image built by the run that published it, which can be a later commit than the one it is named for; the workload directory is the same in both.
If the history cannot be read, the archive is published under the commit of the run.
The step that saves the image names `bash` as its shell, which GitHub runs with `pipefail`, so a save that failed fails the job instead of publishing a cut archive, and `scripts/check-workflows.sh` fails when it does not.
The archive is published by a job of its own, which pulls the image the image job pushed; the KVM job does not need it, so a release GitHub refuses fails the workflow without stopping the end-to-end check.
A run for `main` is not cancelled by a later push, because each source push starts the workflow and would otherwise stop the KVM job and the archive job of the run before it.
Runs for `main` wait for one another, and while one is running only the newest of those waiting is kept, so on a busy `main` a commit in the middle can have no run and no image tag of its own; the run that follows covers its changes.
`scripts/check-workflows.sh` fails when the workflow cancels a superseded run for anything but a pull request, when its archive job does not check out the whole history, or when the KVM job needs a job that makes a release, and `scripts/tests/rl-workload-release-contract.sh` holds the choice of commit on a history it makes.
The KVM job passes `--accept-unverified processes` to the end-to-end check, so on the hosted runner an unread process table does not fail the job, while a process of the run that is seen, an unread namespace list and an unread nftables list do.
Nothing in this branch has run that job; the trigger, the flag, the concurrency rule and the archive job are unmeasured until a push to `main` runs them.
`scripts/check-workflows.sh` fails when `kernel/**` is missing from the `paths` of either CI trigger or `crates/**`, `kernel/**`, `scripts/**`, `Cargo.toml`, `Cargo.lock` or `rust-toolchain.toml` is missing from the `paths` of the RL workload push trigger, or when either list also holds a negated entry, and `scripts/tests/check-workflows-contract.sh`, which `scripts/check.sh` runs, holds that check to the trigger a path is listed under.
No workflow was run for this change; the triggers were read and checked by that script.

## Cost controls

Every platform the README claims is checked on every change that can break it, because a matrix that runs only weekly let macOS and Windows stay red for months unseen.
The CI workflow runs only when Rust, benchmark, kernel, script, or its own workflow inputs change, and the Portability workflow only when Rust, benchmark, script, or its own workflow inputs change, so a documentation-only change starts no macOS or Windows runner.
Security tool installation runs only when relevant policy or dependency inputs change, plus the weekly drift scan.
The self-hosted KVM runner does not queue work for every commit.
Release packaging does not run outside tag or manual validation events.
The Fuzz workflow runs every target `fuzz/Cargo.toml` lists, so each target added costs its 30 seconds on a pull request and its 300 seconds on the weekly run; the workflow was added together with `bundle_archive`, `control_frames`, `launch_page`, `ledger_records`, `net_tx_offload`, `snapshot_state` and `virtio_mem`, beside the two targets that were there before, and no run of it was observed when this was written.
Every repeatable workflow cancels an older run for the same ref when a newer commit supersedes it, except the RL workload workflow on `main`, the KVM smoke workflow and the release bundle, which let a started run finish.

## Proof boundaries

Green CI means the repository compiled and passed its declared tests on the selected hosted runner.
Green portability means the portable client paths passed on the macOS, Windows, Linux ARM64, and Ubuntu 26.04 runners of that matrix.
Green KVM smoke means the isolated Linux runner completed the smoke contract defined by `scripts/kvm-smoke.sh`.
None of those results establishes latency, density, or production admission.
Those claims require retained benchmark artifacts and the evidence gates in the benchmark contract.

## Operator commands

Use the GitHub Actions interface or GitHub CLI to dispatch Portability, Security and dependencies, KVM smoke, or Release bundle when a change needs validation before its normal scheduled or release trigger.
Do not add a broad push trigger to obtain a one-time result.
If a new mandatory platform enters the release contract, add it to the portability matrix and the native release bundle in the same change.
