# The SOMA default sandbox image with a live browser in it: `node:22` (Debian bookworm) plus
# Chromium, the fonts a page needs to render, and nothing else.
#
# Build it for the guest architecture:
#
#   docker build --platform=linux/amd64 -t soma-browser-default:1 workloads/browser-default
#
# The base is pinned by index digest, the way `workloads/large-dax` and `kernel/Dockerfile` pin
# theirs, so the image names one reviewed `node:22` rather than whatever the tag points at the
# day it is built. Move the pin deliberately:
#
#   docker buildx imagetools inspect node:22 | head -3
FROM debian:bookworm-slim AS fsync-builder
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends gcc libc6-dev \
 && printf '%s\n' \
      '#include <fcntl.h>' \
      '#include <stdio.h>' \
      '#include <unistd.h>' \
      'int main(int argc, char **argv) {' \
      '  if (argc < 2) { sync(); return 0; }' \
      '  int rc = 0;' \
      '  for (int i = 1; i < argc; i++) {' \
      '    int fd = open(argv[i], O_RDONLY);' \
      '    if (fd < 0) { perror(argv[i]); rc = 1; continue; }' \
      '    if (fsync(fd) < 0) { perror(argv[i]); rc = 1; }' \
      '    close(fd);' \
      '  }' \
      '  return rc;' \
      '}' > /tmp/fsync.c \
 && gcc -O2 -static -s -o /tmp/fsync /tmp/fsync.c

ARG NODE_IMAGE=node@sha256:0e5f906573693feaa1e21057ebdcfdb5bd5021f050b2dc7c9deceb629c7da2a8
FROM ${NODE_IMAGE}

ENV DEBIAN_FRONTEND=noninteractive

# Why each package is here:
#
#   chromium                 the browser. Debian ships it with every shared library it links
#                            (nss, gbm, atk, cups, asound, xkbcommon, ...), so there is no
#                            second list of libraries to keep in step with the browser.
#   fonts-liberation         metric-compatible Arial, Times New Roman, and Courier New; most
#                            pages name one of them.
#   fonts-noto-core          Latin, Cyrillic, Greek, Arabic, Hebrew, Indic, and Thai scripts.
#   fonts-noto-cjk           Chinese, Japanese, and Korean. This is the largest single package
#                            and the reason fonts are measured separately in the design.
#   fonts-noto-color-emoji   emoji, which render as empty boxes otherwise.
#
# `--no-install-recommends` keeps Mesa's software stack and the desktop integration out; the
# browser runs headless and needs neither. The index lists are removed because nothing at
# capture time can use them (a Generation's warm plan has no network) and a sandbox that runs
# `apt-get update` fetches them fresh either way, exactly as it does on plain `node:22`.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      chromium \
      fonts-liberation \
      fonts-noto-cjk \
      fonts-noto-color-emoji \
      fonts-noto-core \
 && fc-cache -f \
 && apt-get clean \
 && find /var/lib/apt/lists -type f -delete \
 && chromium --version

# The page-cache warm list the guest agent reads before a Generation is captured (`/etc/soma/warm`,
# one absolute path per line). Reading a file populates the guest page cache, the capture records
# those pages, and every restored Instance starts with them already resident, so the first
# browser start in a fresh sandbox reads nothing from disk.
#
# Naming a list replaces the agent's conventional one, so the interpreters the conventional list
# would have warmed are named here too. The browser binary and the shared libraries it links come
# from `ldd` at build time rather than from a hand-kept list, so a Chromium upgrade cannot leave
# the list naming a library the new build no longer loads. The agent bounds a list at 256 entries
# and 512 MiB per file; this one is about 115 entries and 460 MiB in all.
#
# Only reading happens at capture. Nothing here starts a browser, so the snapshot holds no
# browser process, no profile, and no random state shared between Instances.
RUN mkdir -p /etc/soma \
 && { \
      echo /usr/lib/chromium/chromium; \
      echo /usr/lib/chromium/resources.pak; \
      echo /usr/lib/chromium/icudtl.dat; \
      echo /usr/lib/chromium/v8_context_snapshot.bin; \
      echo /usr/lib/chromium/chrome_100_percent.pak; \
      echo /usr/local/bin/node; \
      echo /usr/bin/python3; \
      ldd /usr/lib/chromium/chromium | awk '/=> \//{print $3}'; \
    } | awk '!seen[$0]++' > /etc/soma/warm \
 && test "$(wc -l < /etc/soma/warm)" -gt 50

# Docker Engine, Compose and Buildx, started lazily.
#
# The guest has no init system, so nothing starts the engine at boot and the snapshot holds no
# daemon. `/usr/local/bin/docker` runs `soma-docker-ensure` first, which starts dockerd on first
# use (see workloads/docker-engine/README.md). The guest agent mounts cgroup v2 and binds the
# engine's data root onto the writable head when it finds /usr/bin/dockerd in the image.
#
# The pinned install script is shared with the other MIOSA images and expects systemd, so a
# no-op systemctl stands in for the duration of the install only.
#
# Build with the engine directory as a named context:
#   docker build --platform=linux/amd64 --build-context docker-engine=workloads/docker-engine \
#     -t soma-browser-default:1 workloads/browser-default
COPY --from=docker-engine install-docker-ce.sh /tmp/install-docker-ce.sh
RUN printf '#!/bin/sh\nexit 0\n' > /usr/bin/systemctl \
 && chmod 0755 /usr/bin/systemctl \
 && printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d \
 && chmod 0755 /usr/sbin/policy-rc.d \
 && DOCKER_SOCKET_ACTIVATED=0 bash /tmp/install-docker-ce.sh \
 && rm -f /usr/bin/systemctl /usr/sbin/policy-rc.d /tmp/install-docker-ce.sh \
 && find /var/lib/apt/lists -type f -delete \
 && docker --version && docker compose version && docker buildx version
COPY --from=docker-engine --chmod=0644 daemon.json /etc/docker/daemon.json
COPY --from=docker-engine --chmod=0755 soma-docker-ensure /usr/local/libexec/soma-docker-ensure
COPY --from=docker-engine --chmod=0755 docker-wrapper /usr/local/bin/docker

# The display stack the live browser needs for a headed Chromium: the daemon starts its own Xvfb on :99 and serves
# the whole screen through ffmpeg x11grab, with xdotool for input. python3-pip is for users and the code interpreter;
# libegl1/libgles2 provide EGL/GLES support for headless WebGL and Playwright.
RUN apt-get update \
 && apt-get install -y --no-install-recommends xvfb xauth xdotool ffmpeg python3-pip python3-setuptools libegl1 libgles2 \
 && apt-get clean \
 && find /var/lib/apt/lists -type f -delete \
 && command -v Xvfb xauth xdotool ffmpeg pip3

# Zero-config Playwright, Puppeteer Core, and browser-use backed by the pre-installed system Chromium
# so `playwright.chromium.launch()` works with zero `executablePath` boilerplate and zero duplicate downloads.
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/playwright-browsers \
    PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 \
    PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH=/usr/bin/chromium \
    PUPPETEER_SKIP_DOWNLOAD=true \
    PUPPETEER_EXECUTABLE_PATH=/usr/bin/chromium

RUN npm install -g playwright puppeteer-core \
 && pip3 install --no-cache-dir --break-system-packages playwright browser-use \
 && python3 -c '
import glob, json, os
base = os.environ["PLAYWRIGHT_BROWSERS_PATH"]
chrome = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH"]
revs = {"chromium": set(), "chromium-headless-shell": set()}
for p in glob.glob("/usr/local/lib/node_modules/**/browsers.json", recursive=True) + \
         glob.glob("/usr/local/lib/python*/**/browsers.json", recursive=True) + \
         glob.glob("/usr/lib/python*/**/browsers.json", recursive=True):
    try:
        for b in json.load(open(p)).get("browsers", []):
            if b.get("name") in revs and b.get("revision"):
                revs[b["name"]].add(str(b["revision"]))
    except Exception:
        pass
for rev in revs["chromium"]:
    for rel in ("chrome-linux/chrome", "chrome-linux64/chrome"):
        dst = os.path.join(base, f"chromium-{rev}", rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if not os.path.lexists(dst):
            os.symlink(chrome, dst)
for rev in revs["chromium-headless-shell"]:
    for rel in ("chrome-linux/headless_shell", "chrome-headless-shell-linux64/chrome-headless-shell"):
        dst = os.path.join(base, f"chromium_headless_shell-{rev}", rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if not os.path.lexists(dst):
            os.symlink(chrome, dst)
' \
 && rm -rf /root/.npm /root/.cache

COPY --from=fsync-builder --chmod=0755 /tmp/fsync /usr/local/bin/fsync
