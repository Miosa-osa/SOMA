"""The filesystem half of the provider contract, over `soma machine file`.

Each call is one operation of the guest control protocol, so it carries exact
bytes, needs no tool inside the image, and is bounded by the command line: one
read or write holds at most 4 MiB.
"""

from __future__ import annotations

import os
import tempfile
from typing import Any

from . import envelope as envelopes
from .errors import FilesystemRefused, NotSupportedYet, OutputLimitExceeded, ProtocolError
from .process import Cli

__all__ = ["Filesystem", "GuestPath"]

GuestPath = str | bytes | os.PathLike[str]

_REFUSED = "filesystem_refused"


class Filesystem:
    """The files of one running sandbox."""

    def __init__(self, instance_id: str, cli: Cli) -> None:
        self.instance_id = instance_id
        self._cli = cli

    def read_file(self, path: GuestPath) -> bytes:
        """Read a whole file."""

        return envelopes.captured_bytes(self._call("read", path).get("content"))

    def write_file(self, path: GuestPath, contents: bytes | str) -> None:
        """Replace a file with exactly these bytes, or with text as UTF-8."""

        payload = contents.encode("utf-8") if isinstance(contents, str) else contents
        # The command line takes contents from a file, because an argument is text.
        with tempfile.TemporaryDirectory(prefix="soma-write-") as directory:
            source = os.path.join(directory, "content")
            with open(source, "wb") as file:
                file.write(payload)
            self._call("write", path, "--content-file", source)

    def mkdir(self, path: GuestPath, *, parents: bool = True) -> None:
        """Create a directory and any parent it needs."""

        if not parents:
            raise NotSupportedYet(
                "filesystem.mkdir(parents=False)",
                "the soma command line always creates missing parents",
            )
        self._call("mkdir", path)

    def readdir(self, path: GuestPath) -> list[str]:
        """List the names in a directory.

        A name that is not UTF-8 is decoded as `os.fsdecode` does, and can be
        passed back to any other method unchanged. A directory too large for one
        answer raises `OutputLimitExceeded` rather than returning part of it.
        """

        result = self._call("list", path)
        entries = result.get("entries")
        if not isinstance(entries, list):
            raise ProtocolError("the directory listing has no entries")
        if result.get("more_entries"):
            raise OutputLimitExceeded(
                "listing_incomplete",
                "the directory holds more entries than one listing carries",
            )
        return [
            os.fsdecode(envelopes.captured_bytes(entry.get("name")))
            for entry in entries
            if isinstance(entry, dict)
        ]

    def exists(self, path: GuestPath) -> bool:
        """Report whether a path exists."""

        exists = self._call("exists", path).get("exists")
        if not isinstance(exists, bool):
            raise ProtocolError("the existence check has no answer")
        return exists

    def remove(self, path: GuestPath, *, recursive: bool = False) -> None:
        """Remove a file or an empty directory, or a whole tree with `recursive`."""

        self._call("remove", path, *(("--recursive",) if recursive else ()))

    def _call(self, verb: str, path: GuestPath, *flags: str) -> dict[str, Any]:
        envelope = self._cli.invoke(
            [
                "machine",
                "file",
                verb,
                "--instance-id",
                self.instance_id,
                *flags,
                "--",
                os.fsdecode(path),
            ],
            tolerate=(_REFUSED,),
        )
        result = envelope.result or {}
        if envelope.error is not None:
            raise FilesystemRefused(
                _REFUSED,
                f"the sandbox declined to {verb}: {result.get('refusal', 'unknown')}",
                refusal=str(result.get("refusal", "unknown")),
            )
        return result

    def __repr__(self) -> str:
        return f"Filesystem(instance_id={self.instance_id!r})"
