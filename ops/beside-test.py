"""Drives beside.py with a stand-in for cargo, which hands its runner one program after another as `cargo test` does."""
import os
import pathlib
import signal
import subprocess
import sys
import tempfile

BESIDE = pathlib.Path(__file__).with_name("beside.py").resolve()
RUNNER = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"
CARGO = f"""
import os, subprocess, sys
runner = os.environ.get("{RUNNER}", "").split()
code = 0
for program in sys.argv[1:]:
    package = os.path.dirname(os.path.dirname(program))
    env = os.environ | {{"PACKAGE": package}}
    code |= subprocess.run([*runner, program, "--quiet"], cwd=package, env=env).returncode
    print("cargo is past", os.path.basename(program), flush=True)
sys.exit(101 if code else 0)
"""


def program(root, path, script):
    file = root / path
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text("#!/bin/sh\n" + script)
    file.chmod(0o755)
    return str(file)


def tested(root, at_once, *programs):
    (root / "cargo.py").write_text(CARGO)
    ended = subprocess.run(
        [sys.executable, str(BESIDE), str(at_once), "", sys.executable, str(root / "cargo.py"), *programs],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    return ended.returncode, ended.stdout


with tempfile.TemporaryDirectory() as temp:
    root = pathlib.Path(temp).resolve()

    os.mkfifo(root / "meet")
    code, said = tested(
        root, 2,
        program(root, "a/deps/waits", f'read met < "{root}/meet"; echo "waited for $met"\n'),
        program(root, "b/deps/comes", f'echo "the other" > "{root}/meet"\n'),
    )
    assert code == 0 and "waited for the other" in said, said
    print("two programs that wait for each other both end")

    code, said = tested(
        root, 2,
        program(root, "a/deps/comes", f'echo "a program" > "{root}/meet"\n'),
        program(root, "b/doc/rust_out", f'read met < "{root}/meet"; echo "waited for $met"\n'),
    )
    assert code == 0 and "waited for a program" in said, said
    print("a program goes while the command goes on")

    code, said = tested(
        root, 1,
        program(root, "a/deps/tells", 'echo "in $PWD for $PACKAGE with $1"\n'),
        program(root, "b/doc/rust_out", 'echo "a documentation test"\n'),
    )
    assert code == 0 and f"in {root}/a for {root}/a with --quiet" in said, said
    assert said.index("a documentation test") < said.index("cargo is past rust_out") < said.index("in " + str(root)), said
    print("a program runs in the folder, environment and arguments cargo gave it, a documentation test at once")

    built = program(root, "c/debug/built", "echo a program the test built and ran\n")
    calls_cargo = f'{sys.executable} "{root}/cargo.py" {built}\n'
    for path in ("a/deps/calls_cargo", "a/doc/rust_out"):
        code, said = tested(root, 1, program(root, path, calls_cargo))
        assert code == 0 and "a program the test built and ran" in said, said
    print("a test that calls cargo itself has cargo run what it built")

    code, said = tested(
        root, 2,
        program(root, "a/deps/falls", "echo why it fell; exit 3\n"),
        program(root, "b/deps/stands", "echo stood\n"),
    )
    assert code == 1 and "why it fell" in said and "stood" in said, said
    assert f"error: {root}/a/deps/falls --quiet: exit 3" in said, said
    print("a program that fails fails the run, and the others still run")

    code, said = tested(
        root, 2,
        program(root, "a/doc/rust_out", "exit 101\n"),
        program(root, "b/deps/stands", "echo stood\n"),
    )
    assert code == 1 and "stood" in said and "exit 101" in said, said
    print("a command that fails fails the run, and the programs it handed over still run")

    os.mkfifo(root / "end")
    hangs = program(root, "a/deps/hangs", f'echo "test one::hangs has been running for over 60 seconds"; read end < "{root}/end"\n')
    leaves = program(root, "b/deps/leaves", "echo stood; sleep 600 & echo $!\n")
    (root / "cargo.py").write_text(CARGO)
    going = subprocess.Popen(
        [sys.executable, str(BESIDE), "2", "", sys.executable, str(root / "cargo.py"), hangs, leaves],
        stdout=subprocess.PIPE, text=True,
    )
    said = [going.stdout.readline() for _ in range(6)]
    assert f"{hangs} --quiet: test one::hangs has been running for over 60 seconds\n" in said, said
    os.kill(int(said[said.index("stood\n") + 1]), signal.SIGTERM)
    (root / "end").write_text("now\n")
    assert going.wait() == 0
    print("a test that goes on is named while it does, and a program whose child holds its output still ends")
