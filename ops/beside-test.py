"""Drives beside.py with a stand-in for cargo, which says what it built and tests the documentation as each case has it."""
import json
import os
import pathlib
import signal
import subprocess
import sys
import tempfile

BESIDE = pathlib.Path(__file__).with_name("beside.py").resolve()
MESSAGES = "--message-format=json-render-diagnostics"
CARGO = """#!/bin/sh
case "$*" in
*--no-run*) exec sh "${0%/*}/builds" ;;
*"(line "*) exec sh "${0%/*}/documents" "$@" ;;
*metadata*) exec cat "${0%/*}/packages" ;;
esac
exit 64
"""
FOR_EVER = 'read met < "$ROOT/never"\n'


def program(root, path, script, fresh=False, kind="lib"):
    """A test program of the crate its path begins with, and the line of the build that says it."""
    file = root / path
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text("#!/bin/sh\n" + script)
    file.chmod(0o755)
    crate = root / pathlib.Path(path).parts[0]
    target = {"name": file.name, "kind": [kind]}
    said = {
        "reason": "compiler-artifact", "manifest_path": f"{crate}/Cargo.toml", "target": target, "profile": {"test": True}, "executable": str(file), "fresh": fresh
    }
    return f"echo '{json.dumps(said)}'\n"


def binary(root, crate, name):
    """The line of the build that says a binary of the crate is built."""
    target = {"name": name, "kind": ["bin"]}
    said = {
        "reason": "compiler-artifact", "manifest_path": f"{root}/{crate}/Cargo.toml", "target": target, "profile": {"test": False}, "executable": f"{root}/{name}", "fresh": False
    }
    return f"echo '{json.dumps(said)}'\n"


def links(*paths):
    """The line of the build that says what a crate's build script links against."""
    return f"echo '{json.dumps({'reason': 'build-script-executed', 'linked_paths': paths})}'\n"


def started(root, at_once, builds, documents="", options=(), preload=(), inherits=""):
    for name, script in (("cargo", CARGO), ("builds", builds), ("documents", documents)):
        (root / name).write_text(script)
    (root / "cargo").chmod(0o755)
    return subprocess.Popen(
        [sys.executable, str(BESIDE), *preload, str(at_once), str(root / "cargo"), "test", *options],
        env=os.environ | {"ROOT": str(root), "LD_LIBRARY_PATH": inherits}, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )


def tested(*case, **more):
    going = started(*case, **more)
    said = going.communicate()[0]
    return going.returncode, said


with tempfile.TemporaryDirectory() as temp:
    root = pathlib.Path(temp).resolve()
    for name in ("meet", "never", "end"):
        os.mkfifo(root / name)
    waits = 'read met < "$ROOT/meet"; echo "waited for $met"\n'
    falls = program(root, "falls/deps/falls", "echo why it fell; exit 3\n")
    stands = program(root, "stands/deps/stands", "echo stood\n")

    code, said = tested(
        root, 2,
        program(root, "a/deps/waits", waits) + program(root, "b/deps/comes", 'echo "the other" > "$ROOT/meet"\n'),
    )
    assert code == 0 and "waited for the other" in said and "2 test programs, 2 at once" in said, said
    print("two programs that wait for each other both end")

    code, said = tested(root, 1, program(root, "a/deps/comes", 'echo "a program" > "$ROOT/meet"\n') + waits)
    assert code == 0 and "waited for a program" in said, said
    print("a program goes while cargo builds on")

    code, said = tested(
        root, 1,
        program(root, "a/deps/tells", 'echo "in $PWD for $CARGO_MANIFEST_DIR with $1"\n'),
        'echo "documents with $*"\n', options=["--locked", "--", "--quiet"],
    )
    assert code == 0 and f"in {root}/a for {root}/a with --quiet" in said, said
    assert f"documents with test --locked {MESSAGES} -- (line  --quiet" in said, said
    print("a program runs in its crate's folder with the arguments given, and so do the documentation tests")

    tells = program(root, "target/debug/deps/tells", 'echo "loads from <$LD_LIBRARY_PATH>"\n')
    made, elsewhere = f"{root}/target/debug/build/engine/out", "/usr/lib/engine"
    toolchain = subprocess.run(["rustc", "--print", "target-libdir"], check=True, capture_output=True, text=True).stdout.strip()
    code, said = tested(root, 1, links(f"native={made}", elsewhere) + tells, inherits="/inherited")
    assert code == 0 and f"loads from <{made}:{root}/target/debug:{root}/target/debug/deps:{toolchain}:/inherited>" in said, said
    print("a program loads the libraries cargo would have it load, those a build script left among them")

    code, said = tested(root, 1, 'echo "built at $(nice)"\n' + program(root, "a/deps/yields", 'echo "tested at $(nice)"\n'))
    built_at, tested_at = (int(said.split(at)[1].split()[0]) for at in ("built at ", "tested at "))
    assert code == 0 and tested_at == min(built_at + 10, 19), said
    print("a program yields the processor to cargo and its compilers")

    turns = "n=0; while [ $n -lt 1500000 ]; do n=$((n+1)); done\n"
    code, said = tested(root, 2, program(root, "a/deps/light", "exit 0\n", fresh=True) + program(root, "b/deps/heavy", turns) + binary(root, "c", "last"))
    compiled, spent = said.split("2 test programs")
    assert code == 0 and "2 compiled" in compiled, said
    assert [line.split(" s  ")[1] for line in compiled.splitlines()[-2:]] == ["heavy (its tests)", "last (bin)"], said
    costs = [line.split() for line in spent.splitlines()[1:]]
    assert [cost[2] for cost in costs] == [f"{root}/b/deps/heavy", f"{root}/a/deps/light"] and int(costs[0][0]) > 0, said
    print("the run ends with what cargo compiled last and what the test programs spent, the costliest first")

    code, said = tested(root, 1, stands, stands + "echo documented\n")
    assert code == 0 and said.count("stood") == 1 and "documented" in said, said
    print("a program cargo names again as it tests the documentation runs once")

    for chosen in ("--tests", "--test=one"):
        code, said = tested(root, 1, stands, "echo documented\n", options=[chosen, "--", "--lib"])
        assert code == 0 and "stood" in said and "documented" not in said, said
    print("a call that chooses its targets asks for no documentation tests, as cargo's own does")

    code, said = tested(
        root, 1,
        program(root, "a/deps/tells", 'echo "a program with $LD_PRELOAD"\n') + 'echo "cargo with <$LD_PRELOAD>"\n',
        preload=["--preload", f"{root}/library.so"],
    )
    assert code == 0 and f"a program with {root}/library.so" in said and "cargo with <>" in said, said
    print("a library to preload is in the test programs and not in cargo")

    code, said = tested(
        root, 1,
        program(root, "a/deps/holds", waits) + program(root, "b/deps/old", "echo old\n", fresh=True) + program(root, "c/deps/new", "echo new\n"),
        'echo "all being built" > "$ROOT/meet"\n',
    )
    assert code == 0 and said.index("all being built") < said.index("new\n") < said.index("old\n"), said
    print("a program this build compiled goes before one that stood built")

    tool = {"name": "tool", "kind": ["bin"]}
    packages = [{"manifest_path": f"{root}/{crate}/Cargo.toml", "targets": targets} for crate, targets in (("a", [tool]), ("b", []))]
    (root / "packages").write_text(json.dumps({"packages": packages}))
    drives = program(root, "a/deps/drives", 'echo "driving $(cat "$ROOT/tool")"\n', kind="test")
    others = program(root, "a/deps/a", "echo stood\n") + program(root, "b/deps/other", 'echo "another" > "$ROOT/meet"\n', kind="test")
    (root / "tool").write_text("what an earlier build left")
    code, said = tested(root, 1, drives + others + waits + 'echo "what this one made" > "$ROOT/tool"\n' + binary(root, "a", "tool"))
    assert code == 0 and "waited for another" in said and "driving what this one made" in said, said
    print("a program of tests/ waits for its package's binaries, and no other program does")

    code, said = tested(root, 1, drives)
    assert code == 0 and "driving" in said, said
    print("a binary cargo leaves out holds no program once the build is over")

    for ends in (falls + FOR_EVER, "exit 101\n"):
        code, said = tested(root, 1, drives + ends)
        assert code == 1 and "driving" not in said, said
    print("a program whose binaries were not built is not run")

    code, said = tested(root, 1, stands, options=[MESSAGES])
    assert code == 0 and '"compiler-artifact"' in said, said
    code, said = tested(root, 1, stands)
    assert code == 0 and '"compiler-artifact"' not in said, said
    print("cargo's messages go on to who asked for them, and to no one else")

    code, said = tested(
        root, 1,
        program(root, "a/deps/falls", waits + "exit 3\n") + stands + 'echo "two" > "$ROOT/meet"\n' + FOR_EVER,
        "echo documented\n",
    )
    assert code == 1 and "waited for two" in said and "stood" in said and "documented" not in said, said
    assert f"error: {root}/a/deps/falls: exit 3" in said and said.count("error: ") == 1, said
    assert "cargo was stopped" in said, said
    print("a program that fails stops the build, and what was built still runs")

    code, said = tested(
        root, 1, program(root, "a/deps/falls", waits + "exit 3\n"), 'echo "documentation" > "$ROOT/meet"\n' + FOR_EVER
    )
    assert code == 1 and "waited for documentation" in said and "cargo was stopped" in said, said
    print("a program that fails stops the documentation tests")

    code, said = tested(root, 1, stands + "exit 101\n", "echo documented\n")
    assert code == 1 and "stood" in said and "test: exit 101" in said and "documented" not in said, said
    print("a build that fails fails the run, and what was built still runs")

    code, said = tested(root, 1, falls + "exit 101\n")
    assert code == 1 and "falls: exit 3" in said and ("test: exit 101" in said or "cargo was stopped" in said), said
    print("a build and a program that both fail are both named")

    code, said = tested(root, 1, stands, "exit 101\n")
    assert code == 1 and "stood" in said and "test: exit 101" in said, said
    print("a documentation test that fails fails the run")

    code, said = tested(root, 1, stands + "kill -TERM $$\n")
    assert code == 1 and "stood" in said and "test: exit -15" in said, said
    print("a cargo that no failed program stopped fails the run")

    lost = program(root, "a/deps/lost", "")
    (root / "a/deps/lost").unlink()
    code, said = tested(root, 1, lost + stands)
    assert code == 1 and "FileNotFoundError" in said, said
    print("a program that cannot be started fails the run")

    hangs = program(root, "a/deps/hangs", 'echo "test one::hangs has been running for over 60 seconds"; read end < "$ROOT/end"\n')
    leaves = program(root, "b/deps/leaves", 'echo stood; sleep 600 & echo $! > "$ROOT/meet"\n')
    going = started(root, 2, hangs + leaves)
    left = int((root / "meet").read_text())
    said = going.stdout.readline()
    assert said == f"{root}/a/deps/hangs: test one::hangs has been running for over 60 seconds\n", said
    (root / "end").write_text("now\n")
    said = going.stdout.read()
    assert going.wait() == 0 and "stood" in said, said
    os.kill(left, signal.SIGTERM)
    print("a test that goes on is named while it does, and a program whose child holds its output still ends")
