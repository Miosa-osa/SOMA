# SOMA x86_64 guest kernel (machine contract v1)

## Purpose

This directory produces the pinned guest kernel required by the [x86_64 machine contract v1](../docs/engineering/research/x86_64-machine-contract.md) and the [Generation compiler kernel contract](../docs/engineering/research/generation-compiler.md).
The output is one uncompressed Linux ELF `vmlinux` that carries the `XEN_ELFNOTE_PHYS32_ENTRY` note, links every `PT_LOAD` segment at or above guest-physical `0x01000000`, and contains only the facilities the [minimal device surface](../docs/engineering/research/minimal-device-surface.md) needs.
The build is reproducible: the same inputs produce the same `vmlinux` bytes, and every input is pinned by digest.

The kernel is a Generation input.
It is not a running sandbox, and the build itself is not a boot proof or a performance result.

## Pinned inputs

| Input | Pin |
| --- | --- |
| Linux source | `v6.12.107` from kernel.org, `linux-6.12.107.tar.xz`, SHA-256 `a5f8c5be3fde2d6d9ca14e9631642cf1f44487143f11059da730dcd5892e307a` |
| Configuration | `config-x86_64-soma-v1` (full `.config`, regenerated from `soma-v1.fragment` on top of `x86_64_defconfig`) |
| Contract symbols | `required-config.txt` (the machine-contract symbols that must hold after `make olddefconfig`) |
| Builder base image | `ubuntu@sha256:33ceb71981b602c1a7443a53469e4dba065f7503eab3078a2d7a57a2ab987517` (the `docker.io/library/ubuntu:24.04` index digest on 2026-08-29) |
| Toolchain | gcc `13.3.0` (`gcc-13 13.3.0-6ubuntu2~24.04.1`), GNU ld `2.42` (`binutils 2.42-4ubuntu2.10`), GNU Make `4.3` (`make 4.3-4.1build2`) |
| Build metadata | `KBUILD_BUILD_TIMESTAMP=2026-08-29T00:00:00Z`, `KBUILD_BUILD_USER=soma`, `KBUILD_BUILD_HOST=soma-kernel-builder`, `KBUILD_BUILD_VERSION=1`, `SOURCE_DATE_EPOCH=1756425600` |

All pins live in `source.json`, which `build.sh` reads and enforces.

Linux 6.12 is the current longest-supported LTS line that predates the project's verification date and is the same major line Firecracker validates its own x86_64 guest configurations against, while 6.6 would give up two years of virtio, EROFS, and OverlayFS fixes for no contract benefit.
`6.12.107` was the newest 6.12.y tarball published on kernel.org on 2026-08-29.

The toolchain pin is a base-image digest plus one day of Ubuntu's snapshot service, `APT_SNAPSHOT` in `Dockerfile`, so the packages stay the same after Ubuntu publishes newer ones.
`build.sh` also fails closed when `gcc -dumpfullversion`, `ld --version`, or `make --version` differ from `source.json`, and `verify-config.py` fails when the compiler's full version text differs from the pinned configuration.
To take a newer gcc-13 or binutils, move `APT_SNAPSHOT`, re-review the toolchain, and rebuild the kernel as a new Generation input.

## Build

Requirements: Linux x86_64 host, Docker without root, `curl`, `python3`, `sha256sum`.
No kernel build dependencies are needed on the host; everything compiles inside the builder container.

```sh
kernel/build.sh
```

The script performs, in order:

1. Downloads `linux-6.12.107.tar.xz` into `kernel/out/src/` unless a tarball with the pinned SHA-256 already exists, and refuses any other digest.
2. Builds the builder image from `Dockerfile` and records its image identity.
3. Runs the container with `--network none`, the invoking user's uid and gid, and the fixed `KBUILD_*` and `SOURCE_DATE_EPOCH` values.
4. Inside the container verifies gcc, ld, and make versions, extracts a fresh tree, copies `config-x86_64-soma-v1` to `.config`, and runs `make olddefconfig`.
5. Runs `verify-config.py`, which fails if `olddefconfig` flipped or dropped any pinned symbol or if any `required-config.txt` symbol does not hold.
6. Runs `make -j$(nproc) vmlinux` (override the job count with `SOMA_KERNEL_JOBS`).
7. Copies the result to `kernel/out/vmlinux-6.12.107-soma-v1`, writes its `.sha256`, runs `verify-pvh.py`, and writes `kernel/out/manifest.json`.

`kernel/build.sh regen-config` regenerates `config-x86_64-soma-v1` from `soma-v1.fragment` and must be followed by a review of the resulting diff.
The variant kernels carry the version 1 fragment too, so follow it with `kernel/build-variant.sh large regen-config` and `kernel/build-variant.sh desktop regen-config`.
A variant build refuses to compile when its committed configuration is not what the fragments produce.

`kernel/check-build.py` tells whether an existing `kernel/out` was built from this checkout, and `scripts/build-soma.sh` rebuilds when it was not.
`kernel/check-readme-config.py` fails when a configuration value quoted in this file is not the one in `config-x86_64-soma-v1`.

## Outputs

| Path | Content |
| --- | --- |
| `kernel/out/vmlinux-6.12.107-soma-v1` | Uncompressed ELF64 x86_64 kernel with the PVH note; its digest is recorded in `manifest.json`, and no digest of the current configuration's build is retained here |
| `kernel/out/vmlinux-6.12.107-soma-v1.sha256` | SHA-256 of the kernel |
| `kernel/out/manifest.json` | Source tag and digest, config digests, builder image identity and package versions, build environment, job count, timings, output digest and size, and the PVH verification report |
| `kernel/out/final.config` | The `.config` after `make olddefconfig`, which must be identical to the pinned config for every pinned symbol |
| `kernel/out/build.log` | Complete container output |

`kernel/out/` is ignored by Git.
Binaries are never committed; the manifest digests are what a Generation records.

## PVH verification

`verify-pvh.py` uses only the Python standard library and fails closed.
It confirms that the file is ELF64, little-endian, `ET_EXEC`, and `EM_X86_64`; that every `PT_LOAD` segment starts at or above `0x01000000`, ends below 4 GiB, and overlaps no other segment; that exactly one `PT_NOTE` note has name `Xen` and type `18` (`XEN_ELFNOTE_PHYS32_ENTRY`); that the note's descriptor is a 4- or 8-byte little-endian value that fits in 32 bits; and that the entry lies inside the file-backed part of an executable `PT_LOAD` segment.

```sh
python3 kernel/verify-pvh.py kernel/out/vmlinux-6.12.107-soma-v1
python3 kernel/verify-pvh.py kernel/out/vmlinux-6.12.107-soma-v1 --json
```

The KVM boot slice must run the same checks in Rust before loading a segment, because the Python verifier is build evidence and not the runtime loader.

## Configuration notes

The full config is the artifact; `soma-v1.fragment` documents every intended delta from `x86_64_defconfig`.

- `CONFIG_PVH=y`, `CONFIG_KVM_GUEST=y`, `CONFIG_PARAVIRT=y`, `CONFIG_PHYSICAL_START=0x1000000`, `CONFIG_RELOCATABLE=n`, and `CONFIG_RANDOMIZE_BASE=n` fix the link address required by the machine contract.
- `CONFIG_ACPI=n`, `CONFIG_PCI=n`, `CONFIG_EFI=n`, `CONFIG_XEN=n`, `CONFIG_PNP=n`, and `CONFIG_DMI=n` remove firmware and bus discovery.
- `CONFIG_VIRTIO_MMIO=y` with `CONFIG_VIRTIO_MMIO_CMDLINE_DEVICES=y` is the only transport; `virtio_pci`, balloon, console, input, filesystem, and IOMMU virtio devices are off.
- `CONFIG_VIRTIO_MEM=y` with `CONFIG_MEMORY_HOTPLUG=y`, `CONFIG_MEMORY_HOTREMOVE=y`, and `CONFIG_MIGRATION=y` is the live memory resize path; a Generation without a hotplug region has no such device to drive.
- `CONFIG_VIRTIO_BLK`, `CONFIG_VIRTIO_NET`, `CONFIG_VIRTIO_VSOCKETS`, and `CONFIG_HW_RANDOM_VIRTIO` are built in.
- `CONFIG_EROFS_FS=y` without compression support (the Generation profile uses uncompressed EROFS), `CONFIG_EXT4_FS=y`, `CONFIG_OVERLAY_FS=y`, `devtmpfs` with automount, `procfs`, `sysfs`, and `tmpfs`.
- `CONFIG_MODULES=n`, so the guest cannot load code the Generation did not certify.
- `CONFIG_NET=y` with IPv4 and IPv6, and no Ethernet, wireless, or Bluetooth drivers. Netfilter (iptables and nftables, conntrack, NAT, masquerade), `BRIDGE`, `VETH`, `VXLAN`, `MACVLAN` and `DUMMY` are built in only so Docker inside the guest can create its bridge, publish ports and run compose networks. The host profile still enforces egress policy outside the guest; guest netfilter only shapes traffic between the guest's own containers and its uplink, it does not replace host policy.
- `CONFIG_SERIAL_8250=y` with one UART and console support for the diagnostic `ttyS0`; `CONFIG_VT=n` and `CONFIG_INPUT=n`.
- `CONFIG_SECCOMP_FILTER=y`, namespaces, and the cgroup set Docker needs: `pids`, `memory`, `cpu` with `CFS_BANDWIDTH`, `cpuset`, `blkio` (`BLK_CGROUP`), `freezer`, and the `device` controller. cgroup v2 has no device file interface, so runc attaches a BPF device filter: `BPF_SYSCALL` and `CGROUP_BPF` are on, `BPF_JIT` stays off and no BPF networking is enabled. `CONFIG_KEYS=y` lets container runtimes create session keyrings.
- `CONFIG_DEVMEM=y` because the guest agent reads the SOMA launch page through `/dev/mem`, and `CONFIG_IO_STRICT_DEVMEM=n` so it may.
  `CONFIG_STRICT_DEVMEM=y` still holds: it refuses system RAM through `/dev/mem`, the launch page lies outside the guest's RAM, and virtio-mem needs `CONFIG_EXCLUSIVE_SYSTEM_RAM=y`, which depends on it.
- `CONFIG_BLK_DEV_LOOP=y`, so a guest can mount its own disk images.
- No USB, sound, DRM, framebuffer, SCSI, ATA, MD, device mapper, NVMe, RTC, HPET device, watchdog, or hardware monitoring.
- `CONFIG_DEBUG_INFO_NONE=y`, no BTF, no ftrace, no kprobes, no profiling, no KUnit, no runtime tests.
- `CONFIG_IKCONFIG_PROC=y` exposes the exact configuration at `/proc/config.gz` for later Generation verification.

Symbols the fragment cannot disable in Linux 6.12 because Kconfig forces them: `CONFIG_MICROCODE` (`def_bool y`), `CONFIG_HOTPLUG_CPU` (`def_bool y` when `SMP`), `CONFIG_HPET_TIMER` (`def_bool X86_64`), `CONFIG_PERF_EVENTS` (selected by `X86`), `CONFIG_DEBUG_KERNEL` (selected by `EXPERT`, gates only the debug menu), and `CONFIG_NET_FAILOVER` (selected by `VIRTIO_NET`).
`CONFIG_RANDOM_TRUST_CPU` no longer exists in 6.12; the kernel trusts the CPU by default and the machine-contract command line disables that with `random.trust_cpu=off`.
`CONFIG_SMP=y` remains so a later machine-contract version can add vCPUs without a different kernel; version 1 boots one vCPU and the SMP kernel does not require an MP table for that.
`CONFIG_NR_CPUS=8` in this configuration and in both variants, so a Generation of more than 8 vCPUs cannot be compiled with any of these kernels.

## What this does not claim

- Boot evidence is for named kernel bytes, not for this configuration.
  The [PVH kernel boot](../docs/engineering/evidence/2026-08-29-x86_64-pvh-kernel-boot.md) and the [first sandbox command](../docs/engineering/evidence/2026-08-29-x86_64-first-sandbox-command.md) entered `f1af3a142fa39916cfac425a01b16b5f328279823533421c9eec3f192c05b746` through KVM, which predates the Docker, live memory resize, and huge page symbols.
  Later live runs, such as the [runner file contract](../docs/engineering/evidence/2026-11-20-runner-file-contract-live.md), do not record the digest of the kernel they booted.
- `verify-pvh.py` proves ELF layout and note presence, not that the PVH entry code executes correctly under SOMA's initial vCPU state.
- The toolchain is pinned by base-image digest and a dated apt snapshot, so a rebuild needs `snapshot.ubuntu.com` to answer and to keep serving that date.
- Reproducibility evidence is for that same earlier configuration, covers two builds on one host on one date and is recorded in `docs/engineering/evidence/`; it is not a cross-host reproducibility claim.
- No size, boot-time, or restore-time target is claimed.

## Docker support

The fragment carries a Docker block (see "Networking" and "Process isolation" in `soma-v1.fragment`).
`required-config.txt` pins every Docker symbol, so a future regeneration cannot silently drop one.
The result was checked with Moby's `contrib/check-config.sh`: every "Generally Necessary" item holds except `CONFIG_NETFILTER_XT_MATCH_IPVS`, which only Swarm ingress uses.
IPVS, `BTRFS`, and `XFRM` (encrypted overlay) are intentionally absent.

The config change alters the kernel bytes, so the `f1af3a14...` digest recorded in older evidence is the kernel before this block.
A Generation records the digest of the kernel it was built with.
No retained evidence names the digest of a kernel built since, so no boot, size or restore claim is made for one.
Rebuild with `kernel/build.sh` on a Linux x86_64 host (the case-insensitive filesystem on macOS cannot hold the Linux source tree).
