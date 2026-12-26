#!/usr/bin/env python3
"""Runs the test programs of a cargo test command several at once; cargo runs them one after another. ops/README.md § The tests' runner.
beside.py AT_ONCE PRELOAD COMMAND...: each test program, with the library PRELOAD in it, goes beside COMMAND, which has built them all."""
import json
import os
import sys

KEEP = "--keep"
RUNNER = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"
STILL_RUNNING = b"has been running for over"
OVER = "\n"


def keep(handed, program):
    """Cargo starts this once a program, so what it doesn't need is imported below it."""
    env = {name: value for name, value in os.environ.items() if name != RUNNER}
    if os.path.basename(os.path.dirname(program[0])) != "deps":
        os.execve(program[0], program, env)
    with open(handed, "w") as line:
        line.write(json.dumps({"program": program, "folder": os.getcwd(), "env": env}) + "\n")


if sys.argv[1] == KEEP:
    keep(sys.argv[2], sys.argv[3:])
    sys.exit()

import concurrent.futures
import select
import subprocess
import tempfile


def lines_of(program):
    """Each line the program says until it ends, whoever it started that still holds its output."""
    os.set_blocking(program.stdout.fileno(), False)
    ends = os.pidfd_open(program.pid)
    begun, is_over = b"", False
    while not is_over:
        is_over = ends in select.select([program.stdout, ends], [], [])[0]
        while said := program.stdout.read(1 << 16):
            *whole, begun = (begun + said).split(b"\n")
            yield from (line + b"\n" for line in whole)
        is_over = is_over or said == b""
    os.close(ends)
    yield begun


def run(kept):
    name = " ".join(kept["program"])
    program = subprocess.Popen(
        kept["program"], cwd=kept["folder"], env=kept["env"], bufsize=0, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
    )
    lines = []
    for line in lines_of(program):
        lines.append(line)
        if STILL_RUNNING in line:
            print(f"{name}: {line.decode(errors='replace').rstrip()}", flush=True)
    return name, program.wait(), b"".join(lines)


def build(command, runner, handed):
    try:
        return subprocess.run(command, env=os.environ | {RUNNER: runner}).returncode
    finally:
        with open(handed, "w") as line:
            line.write(OVER)


def beside(at_once, preload, command):
    with tempfile.TemporaryDirectory() as folder, concurrent.futures.ThreadPoolExecutor(at_once) as places:
        handed = os.path.join(folder, "handed")
        os.mkfifo(handed)
        runner = f"env LD_PRELOAD={preload} {sys.executable} -IS {os.path.abspath(__file__)} {KEEP} {handed}"
        with open(os.open(handed, os.O_RDWR)) as programs:
            built = places.submit(build, command, runner, handed)
            going = [places.submit(run, json.loads(program)) for program in iter(programs.readline, OVER)]
        code = built.result()
        failed = [f"{' '.join(command)}: exit {code}"] if code else []
        for ended in concurrent.futures.as_completed(going):
            name, code, said = ended.result()
            sys.stdout.buffer.write(f"     Running {name}\n".encode() + said)
            sys.stdout.flush()
            if code:
                failed.append(f"{name}: exit {code}")
    print(f"{len(going)} test programs, {at_once} at once")
    for line in failed:
        print(f"error: {line}")
    return 1 if failed else 0


sys.exit(beside(int(sys.argv[1]), sys.argv[2], sys.argv[3:]))
