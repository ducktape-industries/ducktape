#!/usr/bin/env python3
"""Runs the test programs of a cargo test command several at once; cargo runs them one after another. ops/README.md § The tests' runner.
beside.py AT_ONCE PRELOAD COMMAND...: each test program, with the library PRELOAD in it, waits until COMMAND is over."""
import concurrent.futures
import json
import os
import pathlib
import subprocess
import sys
import tempfile

KEEP = "--keep"
RUNNER = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"


def keep(folder, program):
    env = {name: value for name, value in os.environ.items() if name != RUNNER}
    if pathlib.Path(program[0]).parent.name != "deps":
        os.execve(program[0], program, env)
    kept = {"program": program, "folder": os.getcwd(), "env": env}
    (folder / f"{len(os.listdir(folder)):05}").write_text(json.dumps(kept))


def run(kept):
    with tempfile.TemporaryFile() as said:
        code = subprocess.run(
            kept["program"], cwd=kept["folder"], env=kept["env"], stdin=subprocess.DEVNULL, stdout=said, stderr=subprocess.STDOUT
        ).returncode
        said.seek(0)
        return " ".join(kept["program"]), code, said.read()


def beside(at_once, preload, command):
    with tempfile.TemporaryDirectory() as folder:
        runner = f"env LD_PRELOAD={preload} {sys.executable} {os.path.abspath(__file__)} {KEEP} {folder}"
        code = subprocess.run(command, env=os.environ | {RUNNER: runner}).returncode
        programs = [json.loads(path.read_text()) for path in sorted(pathlib.Path(folder).iterdir())]
    failed = [f"{' '.join(command)}: exit {code}"] if code else []
    with concurrent.futures.ThreadPoolExecutor(at_once) as places:
        for ended in concurrent.futures.as_completed([places.submit(run, program) for program in programs]):
            name, code, said = ended.result()
            print(f"     Running {name}", flush=True)
            sys.stdout.buffer.write(said)
            sys.stdout.flush()
            if code:
                failed.append(f"{name}: exit {code}")
    print(f"{len(programs)} test programs, {at_once} at once")
    for line in failed:
        print(f"error: {line}")
    return 1 if failed else 0


if sys.argv[1] == KEEP:
    keep(pathlib.Path(sys.argv[2]), sys.argv[3:])
else:
    sys.exit(beside(int(sys.argv[1]), sys.argv[2], sys.argv[3:]))
