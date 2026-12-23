#!/usr/bin/env python3
"""Tell whether kernel/out holds the kernel this checkout describes.

Usage: check-build.py [KERNEL_DIRECTORY]

build.sh records the digest of every input in out/manifest.json. This compares
them with the files in the checkout, and the kernel with its recorded digest.
Prints each difference and exits 1 when the kernel must be rebuilt.
"""

import hashlib
import json
import sys
from pathlib import Path


def digest(path):
    found = hashlib.sha256()
    try:
        with path.open("rb") as handle:
            while chunk := handle.read(1 << 20):
                found.update(chunk)
    except OSError:
        return None
    return found.hexdigest()


def differences(kernel):
    source = json.loads((kernel / "source.json").read_text(encoding="utf-8"))
    try:
        built = json.loads((kernel / "out" / "manifest.json").read_text(encoding="utf-8"))
        version = built["kernel_version"]
        recorded = {
            "the source tarball": (built["source"]["tarball_sha256"], source["tarball_sha256"]),
            "the kernel version": (version, source["kernel_version"]),
            "the builder base image": (built["builder"]["base_image"], source["builder_base_image"]),
            "the toolchain": (built["builder"]["toolchain"], source["toolchain"]),
            "the build environment": (built["build"]["env"], source["reproducible_env"]),
            source["config"]: (built["config"]["sha256"], digest(kernel / source["config"])),
            "required-config.txt": (
                built["config"]["required_sha256"],
                digest(kernel / "required-config.txt"),
            ),
            "Dockerfile": (built["builder"]["dockerfile_sha256"], digest(kernel / "Dockerfile")),
            "the built kernel": (
                built["output"]["sha256"],
                digest(kernel / "out" / f"vmlinux-{version}-soma-v1"),
            ),
        }
    except (OSError, ValueError, KeyError, TypeError):
        return ["out/manifest.json is missing or unreadable"]
    return [
        f"{name} is not the one the kernel was built from"
        for name, (then, now) in recorded.items()
        if then != now
    ]


def main():
    kernel = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent
    found = differences(kernel)
    for line in found:
        print(f"  {line}")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
