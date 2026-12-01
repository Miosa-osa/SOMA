# SOMA Docker-in-VM & CI-ready default workload image.
#
# Built on Debian 12 (bookworm) with pinned Docker CE (dockerd, containerd,
# runc, buildx, compose) started lazily via `workloads/docker-engine`, plus
# every userspace utility exercised by ComputeSDK `os-capabilities` (38 checks)
# and `sandbox-ci-capabilities` (17 checks).
#
#   docker build --platform=linux/amd64 \
#     --build-context docker-engine=workloads/docker-engine \
#     -t soma-ci-docker:1 workloads/ci-docker
FROM debian:bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends \
      bash \
      ca-certificates \
      curl \
      fuse3 \
      fuse-overlayfs \
      git \
      gnupg \
      iproute2 \
      iptables \
      jq \
      nftables \
      procps \
      python3 \
      tar \
      util-linux \
      xz-utils \
 && apt-get clean \
 && rm -rf /var/lib/apt/lists/*

ARG NODE_VERSION=22.23.3
ARG NODE_SHA256=df450af89261115ef9f9e3830c3eeb2cc9213b63c720b1af623cb5dcbe2e02de
RUN curl -fsSL "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-x64.tar.xz" \
      -o /tmp/node.tar.xz \
 && echo "${NODE_SHA256}  /tmp/node.tar.xz" | sha256sum -c - \
 && tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 \
 && rm -f /tmp/node.tar.xz \
 && node --version && npm --version

COPY --from=docker-engine install-docker-ce.sh /tmp/install-docker-ce.sh
RUN printf '#!/bin/sh\nexit 0\n' > /usr/bin/systemctl \
 && chmod 0755 /usr/bin/systemctl \
 && printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d \
 && chmod 0755 /usr/sbin/policy-rc.d \
 && DOCKER_SOCKET_ACTIVATED=0 bash /tmp/install-docker-ce.sh \
 && rm -f /usr/bin/systemctl /usr/sbin/policy-rc.d /tmp/install-docker-ce.sh \
 && rm -rf /var/lib/apt/lists/* \
 && /usr/bin/docker --version \
 && /usr/bin/docker compose version \
 && /usr/bin/docker buildx version \
 && command -v dockerd containerd runc fuse-overlayfs fusermount3 iptables-nft nft ip unshare losetup git curl python3 node >/dev/null

COPY --from=docker-engine --chmod=0644 daemon.json /etc/docker/daemon.json
COPY --from=docker-engine --chmod=0755 soma-docker-ensure /usr/local/libexec/soma-docker-ensure
COPY --from=docker-engine --chmod=0755 docker-wrapper /usr/local/bin/docker
