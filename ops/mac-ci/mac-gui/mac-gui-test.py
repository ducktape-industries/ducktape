#!/usr/bin/env python3
# mac-gui-test.py: mac-gui.py against a fake forge: the run's starter it reads, and the ops it sends for a check it may
# or may not run.
import importlib.util
import os
import unittest
from pathlib import Path

os.environ.setdefault("DUCKTAPE_CLI", "/nonexistent/ducktape")
spec = importlib.util.spec_from_file_location("runner", str(Path(__file__).with_name("mac-gui.py")))
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)
u8, u64, text, option = runner.u8, runner.u64, runner.borsh_text, runner.borsh_option


def u32(value):
    return value.to_bytes(4, "little")


def vec(items):
    return u32(len(items)) + b"".join(items)


def check_row(id, run, state):
    job = text("gui") + vec([text("mac-gui")]) + text("") + vec([text("make ui-shots")])
    job += vec([]) + vec([]) + vec([]) + vec([u64(138)])
    row = u64(id) + u64(run) + text("app") + text("c" * 40) + text("integration.toml") + u32(1) + job
    row += u8(runner.CHECK_STATES.index(state))
    row += option(None, u64) + option(None, u64) + u64(100) + option(None, u64) + option(None, u64) + text("") + option(None, text) + option(None, text)
    return row


def ci_run(id, event, by):
    row = u64(id) + text("app") + text("c" * 40) + text("integration.toml") + option("ui", text) + event
    row += option(by, lambda account: u8(0) + u64(account))
    row += u64(90) + option(None, text) + option(None, text)
    return row


OPENED = u8(1) + u64(12)
PUSH = u8(0) + text("refs/heads/main")
MERGE = u8(5) + u64(12)


def reply(tag, body):
    return u8(tag) + u64(500) + body


class Forge:
    def __init__(self, checks, runs):
        self.checks = checks
        self.runs = runs
        self.asked = []
        self.sent = []

    def query(self, request):
        self.asked.append(request)
        tag = request[0]
        if tag == runner.FORGE_QUEUED:
            body = u64(500) + vec(self.checks) + b"\x00"
        elif tag == runner.FORGE_RUN:
            run = self.runs.get(int.from_bytes(request[1:9], "little"))
            body = option(run, lambda row: row)
        else:
            body = vec([])
        reader = runner.Reader(reply(tag, body))
        reader.u8(), reader.u64()
        return reader

    def submit(self, op):
        self.sent.append(op)
        return True, "preconfirmed applied"


class MacGui(unittest.TestCase):
    def setUp(self):
        self.ran = []
        runs = {7: ci_run(7, OPENED, 18), 8: ci_run(8, PUSH, 99), 9: ci_run(9, MERGE, None)}
        self.forge = Forge([check_row(3, 7, "queued"), check_row(4, 8, "queued")], runs)
        runner.forge_query = self.forge.query
        runner.forge_submit = self.forge.submit
        runner.Run.go = lambda run: self.ran.append(run.id)

    def test_queued_reads_its_own_account(self):
        checks = runner.queued()
        self.assertEqual([check["id"] for check in checks], [3, 4])
        self.assertEqual([check["run"] for check in checks], [7, 8])
        self.assertTrue(all(request[1:9] == u64(138) for request in self.forge.asked))

    def test_the_run_names_who_started_it(self):
        self.assertEqual(runner.started_by(7), 18)
        self.assertEqual(runner.started_by(8), 99)

    def test_a_merge_run_and_a_missing_run_name_no_one(self):
        self.assertIsNone(runner.started_by(9))
        self.assertIsNone(runner.started_by(10))

    def test_a_check_of_an_allowed_starter_is_claimed_and_run(self):
        self.assertTrue(runner.take(runner.queued()[0]))
        self.assertEqual(self.forge.sent, [u8(runner.FORGE_CLAIM) + u64(3)])
        self.assertEqual(self.ran, [3])

    def test_a_check_of_another_starter_is_reported_errored_unclaimed(self):
        self.assertFalse(runner.take(runner.queued()[1]))
        self.assertEqual(len(self.forge.sent), 1)
        op = self.forge.sent[0]
        self.assertEqual(op[0], runner.FORGE_REPORT)
        self.assertEqual(op[1:9], u64(4))
        self.assertEqual(op[9], runner.CHECK_STATES.index("errored"))
        self.assertTrue(op.endswith(b"\x00"))
        self.assertEqual(self.ran, [])


if __name__ == "__main__":
    unittest.main()
