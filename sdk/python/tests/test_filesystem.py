"""Listing sandboxes and working with the files inside one."""

from __future__ import annotations

import os
import unittest

from soma import (
    Cli,
    FilesystemRefused,
    NotSupportedYet,
    OutputLimitExceeded,
    ProtocolError,
    Sandbox,
    SandboxNotFound,
    Soma,
    SomaCliError,
)

from fake_cli import INSTANCE_ID, FakeCli, captured, failed, ok

OTHER_ID = "0f3f0a2f4b1d4a6c9d5e8b7a6c5d4e3f"


def filesystem(*responses):
    fake = FakeCli(responses)
    return Sandbox(INSTANCE_ID, Cli("soma", runner=fake)).filesystem, fake


def answer(operation, **members):
    result = {"instance_id": INSTANCE_ID, "operation": operation, **members}
    return ok("machine.file", result)


def refused(operation, refusal):
    return failed(
        "machine.file",
        "filesystem_refused",
        "the guest declined the filesystem operation",
        exit_code=69,
        result={"instance_id": INSTANCE_ID, "operation": operation, "refusal": refusal},
    )


class ListTests(unittest.TestCase):
    def test_list_returns_a_working_handle_for_each_sandbox(self):
        entries = [
            {"instance_id": INSTANCE_ID, "state": "active", "host": "live"},
            {"instance_id": OTHER_ID, "state": "stopped", "host": "absent"},
        ]
        fake = FakeCli(
            [
                ok("machine.list", {"sandboxes": entries, "count": 2}),
                ok("machine.destroy", {"instance_id": OTHER_ID, "state": "destroyed"}),
            ]
        )

        listed = Soma("soma", runner=fake).list()

        self.assertEqual([each.instance_id for each in listed], [INSTANCE_ID, OTHER_ID])
        self.assertEqual(fake.last_call[-2:], ["machine", "list"])
        self.assertEqual(listed[1].destroy(), "destroyed")

    def test_no_sandboxes_is_an_empty_list_and_a_missing_answer_is_not(self):
        empty = FakeCli([ok("machine.list", {"sandboxes": [], "count": 0})])
        self.assertEqual(Soma("soma", runner=empty).list(), [])

        with self.assertRaises(ProtocolError):
            Soma("soma", runner=FakeCli([ok("machine.list", None)])).list()


class FilesystemTests(unittest.TestCase):
    def test_a_read_returns_the_exact_bytes(self):
        files, fake = filesystem(answer("read", content=captured(b"\x00\xffbytes")))

        self.assertEqual(files.read_file("/tmp/a"), b"\x00\xffbytes")
        self.assertEqual(
            fake.last_call[3:],
            ["machine", "file", "read", "--instance-id", INSTANCE_ID, "--", "/tmp/a"],
        )

    def test_a_write_hands_over_the_exact_bytes_and_leaves_no_copy_behind(self):
        for contents, expected in [(b"\x00\xff", b"\x00\xff"), ("h\u00e9", b"h\xc3\xa9")]:
            seen = {}

            def runner(argv, seen=seen):
                source = argv[argv.index("--content-file") + 1]
                with open(source, "rb") as file:
                    seen["bytes"] = file.read()
                seen["source"] = source
                return answer("write", byte_length=len(seen["bytes"]))

            files = Sandbox(INSTANCE_ID, Cli("soma", runner=runner)).filesystem
            files.write_file("/tmp/a", contents)

            self.assertEqual(seen["bytes"], expected)
            self.assertFalse(os.path.exists(seen["source"]))

    def test_a_listing_names_every_entry_even_one_that_is_not_utf8(self):
        entries = [
            {"name": captured(b"a.txt"), "kind": "file"},
            {"name": captured(b"\xff"), "kind": "file"},
        ]
        files, fake = filesystem(
            answer("list", entries=entries, more_entries=False),
            answer("exists", exists=True, kind="file"),
        )

        names = files.readdir("/tmp")

        self.assertEqual([os.fsencode(name) for name in names], [b"a.txt", b"\xff"])
        files.exists("/tmp/" + names[1])
        self.assertEqual(os.fsencode(fake.last_call[-1]), b"/tmp/\xff")

    def test_part_of_a_listing_is_not_returned_as_the_whole(self):
        files, _ = filesystem(answer("list", entries=[], more_entries=True))

        with self.assertRaises(OutputLimitExceeded):
            files.readdir("/tmp")

    def test_exists_mkdir_and_remove(self):
        files, fake = filesystem(
            answer("exists", exists=False),
            answer("mkdir"),
            answer("remove"),
            answer("remove"),
        )

        self.assertIs(files.exists("/tmp/a"), False)
        files.mkdir("/tmp/a/b")
        files.remove("/tmp/a/b")
        self.assertNotIn("--recursive", fake.last_call)
        files.remove("/tmp/a", recursive=True)
        self.assertIn("--recursive", fake.last_call)

    def test_what_the_guest_declines_is_raised_with_its_reason(self):
        files, _ = filesystem(refused("read", "not_found"))

        with self.assertRaises(FilesystemRefused) as raised:
            files.read_file("/none")

        self.assertEqual(raised.exception.refusal, "not_found")

    def test_an_unknown_sandbox_is_not_reported_as_a_missing_file(self):
        files, _ = filesystem(
            failed("machine.file", "machine_not_found", "not found", exit_code=66)
        )

        with self.assertRaises(SandboxNotFound):
            files.exists("/tmp/a")

    def test_a_directory_without_its_parents_is_refused_before_the_binary_runs(self):
        files, fake = filesystem()

        with self.assertRaises(NotSupportedYet) as raised:
            files.mkdir("/tmp/a/b", parents=False)

        self.assertNotIsInstance(raised.exception, SomaCliError)
        self.assertEqual(fake.calls, [])


if __name__ == "__main__":
    unittest.main()
