# SOMA CI / Docker-in-VM workload image

Standalone Debian 12 workload image built for full ComputeSDK `os-capabilities` and
`sandbox-ci-capabilities` support inside a SOMA guest.

## Build

```sh
docker build --platform=linux/amd64 \
  --build-context docker-engine=workloads/docker-engine \
  -t soma-ci-docker:1 workloads/ci-docker
```

Requires a SOMA guest kernel built from `kernel/config-x86_64-soma-v1` (with `CONFIG_FUSE_FS=y`, `CONFIG_TUN=y`, `CONFIG_BLK_DEV_LOOP=y`, `CONFIG_NFT_LIMIT=y`, and full netfilter/bridge/veth/cgroups built in).
