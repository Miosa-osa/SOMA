#!/usr/bin/env python3
"""Fail when a kernel configuration value quoted in README.md is not the pinned one.

Usage: check-readme-config.py [README [CONFIG]]

Every `CONFIG_NAME=value` in the README is compared with config-x86_64-soma-v1.
A symbol the configuration does not mention counts as `n`, as Kconfig drops a
symbol whose dependencies are off.
"""

import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
QUOTED = re.compile(r"\b(CONFIG_[A-Za-z0-9_]+)=([A-Za-z0-9]+)")


def main():
    readme = Path(sys.argv[1]) if len(sys.argv) > 1 else HERE / "README.md"
    config = Path(sys.argv[2]) if len(sys.argv) > 2 else HERE / "config-x86_64-soma-v1"
    pinned = dict(re.findall(r"^(CONFIG_\w+)=(.*)$", config.read_text(encoding="utf-8"), re.M))
    quoted = QUOTED.findall(readme.read_text(encoding="utf-8"))
    if not quoted:
        print(f"{readme.name} quotes no configuration value", file=sys.stderr)
        return 1
    wrong = [
        f"{readme.name} says {symbol}={said}, {config.name} has {pinned.get(symbol, 'n')}"
        for symbol, said in quoted
        if pinned.get(symbol, "n") != said
    ]
    for line in wrong:
        print(line, file=sys.stderr)
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
