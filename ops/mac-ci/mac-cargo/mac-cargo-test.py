#!/usr/bin/env python3
# mac-cargo-test.py: mac-cargo.py against a fake forge: its Queued paging, the check row it reads, and the ops it sends.
import importlib.util
import os
import unittest
from pathlib import Path

os.environ.setdefault("DUCKTAPE_CLI", "/nonexistent/ducktape")
spec = importlib.util.spec_from_file_location("runner", str(Path(__file__).with_name("mac-cargo.py")))
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)
u8, u64, text, option = runner.u8, runner.u64, runner.borsh_text, runner.borsh_option


def u32(value):
    return value.to_bytes(4, "little")


def vec(items):
    return u32(len(items)) + b"".join(items)


def check_row(id, state):
    job = text("macos") + vec([text("mac-cargo")]) + text("rust-1.96.1") + vec([text("cargo test")])
    job += vec([text("A") + text("1")]) + vec([]) + vec([]) + vec([u64(130)])
    row = u64(id) + u64(7) + text("app") + text("c" * 40) + text("gates.toml") + u32(1) + job
    row += u8(runner.CHECK_STATES.index(state))
    row += option(None, u64) + option(None, u64) + u64(100) + option(None, u64) + option(None, u64) + text("") + option(None, text) + option(None, text)
    return row


def reply(tag, body):
    return u8(tag) + u64(500) + body


class Forge:
    def __init__(self, pages):
        self.pages = pages
        self.asked = []
        self.sent = []

    def query(self, request):
        self.asked.append(request)
        tag = request[0]
        if tag == runner.FORGE_QUEUED:
            after = request[1 + 8 :]
            index = 0 if after[0] == 0 else after[5]
            items, more = self.pages[index]
            page = u64(500) + vec(items) + (option(bytes([index + 1]), runner.borsh_bytes) if more else b"\x00")
            reader = runner.Reader(reply(42, page))
        elif tag == runner.FORGE_CHECK:
            reader = runner.Reader(reply(39, option(check_row(int.from_bytes(request[1:9], "little"), "running"), lambda row: row)))
        else:
            reader = runner.Reader(reply(43, vec([])))
        reader.u8(), reader.u64()
        return reader

    def submit(self, op):
        self.sent.append(op)
        return True, "preconfirmed applied"


class MacCargo(unittest.TestCase):
    def setUp(self):
        self.forge = Forge([([check_row(3, "queued")], True), ([check_row(4, "queued")], False)])
        runner.forge_query = self.forge.query
        runner.forge_submit = self.forge.submit

    def test_queued_reads_every_page_for_its_own_account(self):
        checks = runner.queued()
        self.assertEqual([check["id"] for check in checks], [3, 4])
        self.assertTrue(all(request[1:9] == u64(130) for request in self.forge.asked))

    def test_a_check_row_reads_its_job_and_state(self):
        check = runner.check_row(9)
        self.assertEqual(check["id"], 9)
        self.assertEqual(check["state"], "running")
        self.assertEqual(check["job"]["steps"], ["cargo test"])
        self.assertEqual(dict(check["job"]["env"]), {"A": "1"})

    def test_no_needs_means_the_steps_may_run(self):
        self.assertEqual(runner.needed(9), [])

    def test_report_sends_forge_report_with_the_state_index(self):
        runner.report(9, "failed", "step 1 exited 1", "/shared/actions/app/x/log")
        op = self.forge.sent[-1]
        self.assertEqual(op[0], runner.FORGE_REPORT)
        self.assertEqual(op[1:9], u64(9))
        self.assertEqual(op[9], runner.CHECK_STATES.index("failed"))
        self.assertTrue(op.endswith(option("/shared/actions/app/x/log", text)))

    def test_a_running_check_is_not_stopped_from_outside(self):
        run = object.__new__(runner.Run)
        run.id = 9
        self.assertIsNone(run.stopped_from_outside())


if __name__ == "__main__":
    unittest.main()
