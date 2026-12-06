#!/usr/bin/env python3
# report-one.py CHECK STATE SUMMARY: puts a check's existing log (~/mac-cargo/logs/check-CHECK.log) at its folder in files
# and reports it to forge, for a check the runner ran but did not report. STATE is passed, failed or errored.
import importlib.util
import sys
from pathlib import Path

spec = importlib.util.spec_from_file_location("runner", str(Path.home() / "mac-cargo/mac-cargo.py"))
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)
check_id, state, summary = int(sys.argv[1]), sys.argv[2], sys.argv[3]
check = runner.check_row(check_id)
print("check state now:", check["state"], check["repo"], check["commit"], check["job"]["id"])
run = object.__new__(runner.Run)
run.check, run.id, run.log = check, check_id, runner.LOGS / f"check-{check_id}.log"
log, note = run.put_log()
print("log", log, note)
runner.report(check_id, state, f"{summary}; {note}" if note else summary, log)
print("check state after:", runner.check_row(check_id)["state"])
