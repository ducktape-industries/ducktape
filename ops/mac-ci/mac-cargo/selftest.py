#!/usr/bin/env python3
# selftest.py: mac-cargo.py's pieces once, claiming nothing: forge's Queued pages for account 130, a builder command (and
# that builder cannot read admin's home), a worktree of app dc01e01a, and a log put to /shared/jobs/J-777/runner-selftest/.
import importlib.util
import time
from pathlib import Path

spec = importlib.util.spec_from_file_location("runner", str(Path.home() / "mac-cargo/mac-cargo.py"))
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)
print("queued", len(runner.queued()))
check = {"id": 0, "repo": "app", "commit": "dc01e01a2416ea0058ba5ac13e81d76e4b9e1eca", "workflow": "selftest.toml", "attempt": 1,
         "job": {"id": "selftest", "env": [("SELFTEST", "1")], "runs_on": ["mac-cargo"], "steps": []}}
run = object.__new__(runner.Run)
run.check, run.id, run.ended = check, 0, None
run.folder = runner.WORK / "checks" / "check-0"
run.src = run.folder / "src"
run.mirror = runner.WORK / "mirrors" / "app.git"
runner.LOGS.mkdir(exist_ok=True)
run.log = runner.LOGS / f"selftest-{int(time.time())}.log"
run.stopped_from_outside = lambda: None
print("prepare", run.prepare())
env = {**runner.base_env("app"), "OUT": str(run.folder / "out"), "NEEDS": str(run.folder / "needs"), "SELFTEST": "1"}
print("step", run.command(env, run.src, 'id -un; pwd; git log --oneline -1; cargo --version; echo "SELFTEST=$SELFTEST OUT=$OUT"; ls /Users/admin'))
run.cleanup()
runner.check_dir = lambda check: "/shared/jobs/J-777/runner-selftest"
print("put_log", run.put_log())
print(run.log.read_text()[-1500:])
