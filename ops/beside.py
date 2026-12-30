#!/usr/bin/env python3
"""Runs each test program of a workspace as soon as cargo has built it, several at once, but for one that passed before with
all it looks at as it is now. ops/README.md § The tests' runner.
beside.py [--preload LIBRARY] AT_ONCE cargo test OPTIONS [-- ARGS]"""
import argparse
import concurrent.futures
import hashlib
import itertools
import json
import os
import queue
import select
import signal
import subprocess
import sys
import tempfile
import threading
import time

MESSAGES = "--message-format=json-render-diagnostics"
STILL_RUNNING = b"has been running for over"
CHOOSES_TARGETS = {"--lib", "--bins", "--bin", "--examples", "--example", "--tests", "--test", "--benches", "--bench", "--all-targets"}
DOCUMENTATION = "(line "
COMPILED, STOOD_BUILT, OVER = range(3)
YIELDS = 10
COSTLIEST, LATEST = 10, 5
PASSED = ".passed"

printing = threading.Lock()


def say(said):
    with printing:
        sys.stdout.buffer.write(said)
        sys.stdout.flush()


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


def libraries_of(program, linked, toolchain):
    """The folders cargo has a test program load libraries from, in its order. Of those a build script links against, only the ones in the target folder, where its own work lies."""
    deps = os.path.dirname(program)
    target = os.path.dirname(deps)
    made = [folder for folder in linked if folder.startswith(f"{target}/")]
    inherited = os.environ.get("LD_LIBRARY_PATH")
    return ":".join([*made, target, deps, toolchain, *([inherited] if inherited else [])])


def digest(said):
    return hashlib.sha256(said).hexdigest()


def seen(asked, env, target):
    """What a program finds where it looked: a variable's value, a folder's names or a file's bytes. Of a file cargo built, too large to read each time, when it was written and how long it is."""
    if asked.startswith("="):
        return digest(env[asked[1:]].encode(errors="surrogateescape")) if asked[1:] in env else None
    path = asked
    try:
        kind = os.lstat(path).st_mode
        if os.path.isdir(path):
            return [kind, digest("\0".join(sorted(os.listdir(path))).encode(errors="surrogateescape"))]
        if path.startswith(f"{target}/"):
            about = os.stat(path)
            return [kind, about.st_mtime_ns, about.st_size]
        if os.path.isfile(path):
            with open(path, "rb") as file:
                return [kind, digest(file.read())]
        return [kind]
    except OSError:
        return None


def words_in(looked_at):
    """What a program looked at, or None where nobody knows: looks.c says in the first byte whether it is all."""
    with open(looked_at, "rb") as file:
        are_all, words = file.read(1) == b"\0", file.read()
    return {os.fsdecode(word) for word in words.split(b"\0") if word} if are_all else None


def run(program, args, env):
    going = subprocess.Popen(
        [program, *args], cwd=env["CARGO_MANIFEST_DIR"], env=env, bufsize=0, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
    )
    lines = []
    for line in lines_of(going):
        lines.append(line)
        if STILL_RUNNING in line:
            say(f"{program}: ".encode() + line)
    _, status, used = os.wait4(going.pid, 0)
    going.returncode = os.waitstatus_to_exitcode(status)
    return going.returncode, b"".join(lines), used.ru_utime + used.ru_stime


def is_test_program(message):
    return message.get("reason") == "compiler-artifact" and message["profile"]["test"] and message["executable"]


def binary_of(message):
    """The package and the name of the binary this message says is built."""
    is_binary = message.get("reason") == "compiler-artifact" and "bin" in message["target"]["kind"] and not message["profile"]["test"]
    return (message["manifest_path"], message["target"]["name"]) if is_binary else None


def linked_by(message):
    """The folders a build script says to link against, each with or without what kind of library it is for."""
    said = message["linked_paths"] if message.get("reason") == "build-script-executed" else []
    return [path.split("=", 1)[-1] for path in said]


def message_of(line):
    try:
        message = json.loads(line)
    except ValueError:
        return {}
    return message if isinstance(message, dict) else {}


class Beside:
    def __init__(self, at_once, preload, command):
        end = command.index("--") if "--" in command else len(command)
        self.options, self.args = command[:end], command[end + 1 :]
        self.passes_messages = MESSAGES in self.options
        self.documents = not any(option.split("=")[0] in CHOOSES_TARGETS for option in self.options)
        self.programs, self.count = queue.PriorityQueue(), itertools.count()
        self.ended, self.fell, self.cargo = [], threading.Event(), None
        self.binaries, self.built, self.taken, self.held, self.linked = None, set(), set(), [], []
        self.target, self.under, self.notes, self.stood = None, None, None, []
        self.began, self.compiled = time.monotonic(), []
        libraries = [os.environ.get("RUSTC", "rustc"), "--print", "target-libdir"]
        self.toolchain = subprocess.run(libraries, check=True, capture_output=True, text=True).stdout.strip()
        self.at_once, self.preload = at_once, {"LD_PRELOAD": preload} if preload else {}

    def put(self, rank, built=None):
        self.programs.put((rank, next(self.count), built))

    def reads_workspace(self, manifest):
        """Which folders the workspace and what cargo builds of it lie in, and each package's binaries."""
        asked = [self.options[0], "metadata", "--no-deps", "--format-version=1", "--manifest-path", manifest]
        about = json.loads(subprocess.run(asked, check=True, stdout=subprocess.PIPE).stdout)
        self.binaries = {
            package["manifest_path"]: {(package["manifest_path"], target["name"]) for target in package["targets"] if "bin" in target["kind"]}
            for package in about["packages"]
        }
        self.target = about["target_directory"]
        folders = about["workspace_root"], self.target
        self.under = ":".join([*folders, *map(os.path.realpath, folders)])

    def takes(self, message):
        """A program of a package's tests/ may run that package's binaries, which cargo builds in no order with it: it waits for them. What a program links against is said before it is, and the call for the documentation tests says each program again."""
        self.linked += linked_by(message)
        if message.get("reason") == "compiler-artifact" and not message["fresh"]:
            what = "its tests" if message["profile"]["test"] else " ".join(message["target"]["kind"])
            self.compiled.append((time.monotonic() - self.began, f"{message['target']['name']} ({what})"))
        if is_test_program(message):
            if self.binaries is None:
                self.reads_workspace(message["manifest_path"])
            if message["executable"] not in self.taken:
                self.taken.add(message["executable"])
                self.held.append(message)
        elif binary := binary_of(message):
            self.built.add(binary)
        else:
            return
        self.lets_go(lambda held: "test" not in held["target"]["kind"] or self.binaries[held["manifest_path"]] <= self.built)

    def lets_go(self, may_go):
        held, self.held = self.held, []
        for message in held:
            if may_go(message):
                self.put(STOOD_BUILT if message["fresh"] else COMPILED, message)
            else:
                self.held.append(message)

    def env_of(self, built):
        libraries = libraries_of(built["executable"], self.linked, self.toolchain)
        return os.environ | self.preload | {"CARGO_MANIFEST_DIR": os.path.dirname(built["manifest_path"]), "LD_LIBRARY_PATH": libraries}

    def stands(self, program, env):
        """Whether this very program passed when called as now, and all it looked at is as it was: it could not come out otherwise."""
        try:
            with open(f"{program}{PASSED}") as file:
                passed = json.load(file)
        except (FileNotFoundError, ValueError):
            return False
        return passed["args"] == self.args and all(seen(asked, env, self.target) == then for asked, then in passed["saw"].items())

    def keeps(self, program, env, words):
        """Says beside a program that passed what it saw. target-used's sweep keeps it as long as the program, and a cache line only what a run that passed leaves. A line holds notes of this shape, so another shape takes another name than PASSED."""
        saw = {asked: seen(asked, env, self.target) for asked in {program, *words}}
        with open(f"{program}{PASSED}", "w") as file:
            json.dump({"args": self.args, "saw": saw}, file)

    def works(self):
        """Linux keeps niceness a thread, and what a thread starts has its own: every program here yields to cargo and its compilers."""
        os.nice(YIELDS)
        while built := self.programs.get()[2]:
            program, env = built["executable"], self.env_of(built)
            if self.stands(program, env):
                self.stood.append(program)
                continue
            looked_at = os.path.join(self.notes, os.path.basename(program))
            with open(looked_at, "wb") as file:
                file.write(b"?")
            code, said, spent = run(program, self.args, env | {"LOOKED_AT": looked_at, "LOOKED_UNDER": self.under})
            self.ended.append((program, code, said, spent))
            words = words_in(looked_at)
            if not code and words is not None:
                self.keeps(program, env, words)
            if code and not self.fell.is_set():
                say(f"{program} failed: cargo is stopped, and what is built still runs\n".encode())
                self.fell.set()
                self.cargo.terminate()

    def asks(self, *step):
        """What cargo ends with. One that starts as a program falls is stopped here, one that goes on by the program."""
        asked = self.options if self.passes_messages else [*self.options, MESSAGES]
        with subprocess.Popen([*asked, *step], stdout=subprocess.PIPE) as self.cargo:
            if self.fell.is_set():
                self.cargo.terminate()
            for line in self.cargo.stdout:
                message = message_of(line)
                self.takes(message)
                if self.passes_messages or not message:
                    say(line)
        if self.cargo.returncode == 0:
            self.lets_go(lambda held: True)
        return self.cargo.returncode

    def tells(self, what, all_of_them, named):
        print(f"{len(all_of_them)} {what}")
        for seconds, name in named:
            print(f"{seconds:8.0f} s  {name}")

    def goes(self):
        with tempfile.TemporaryDirectory() as self.notes, concurrent.futures.ThreadPoolExecutor(self.at_once) as places:
            going = [places.submit(self.works) for _ in range(self.at_once)]
            try:
                code = self.asks("--no-run") or (self.documents and self.asks("--", DOCUMENTATION, *self.args))
            finally:
                for _ in going:
                    self.put(OVER)
            is_stopped = self.fell.is_set() and code == -signal.SIGTERM
            for place in going:
                place.result()
        failed = [f"{program}: exit {code}" for program, code, _, _ in self.ended if code]
        if code and not is_stopped:
            failed.append(f"{' '.join(self.options)}: exit {code}")
        for program in self.stood:
            say(f"   Unchanged {program}\n".encode())
        for program, _, said, _ in self.ended:
            say(f"     Running {program}\n".encode() + said)
        self.tells("test programs passed before with all they look at as it is now, and did not run again", self.stood, [])
        self.tells("compiled, the last of them after", self.compiled, self.compiled[-LATEST:])
        spent = sorted(((spent, program) for program, _, _, spent in self.ended), reverse=True)
        self.tells(f"test programs, {self.at_once} at once, {sum(each for each, _ in spent):.0f} s of processor time, most of it", spent, spent[:COSTLIEST])
        if is_stopped:
            print("cargo was stopped as a program failed, so what it had not come to is not among these")
        for line in failed:
            print(f"error: {line}")
        return 1 if failed else 0


asked = argparse.ArgumentParser()
asked.add_argument("--preload")
asked.add_argument("at_once", type=int)
asked.add_argument("command", nargs=argparse.REMAINDER)
asked = asked.parse_args()
sys.exit(Beside(asked.at_once, asked.preload, asked.command).goes())
