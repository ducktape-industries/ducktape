"""A release's `founding` step hands on what programs' checkout built, `programs` packs that with the web app and builds nothing, and `founds` passes only when its own node, programs and ducktape-found finish a founding."""
import json
import os
import pathlib
import subprocess
import tempfile

SCRIPT = pathlib.Path(__file__).with_name("release-ducktape.sh").resolve()
NODE = """#!/bin/sh
echo "$3" >> "$TMPDIR/node"
if [ "$3" = start ]; then echo '{"address": "http://127.0.0.1:1"}'; fi
"""
FOUND = """#!/bin/sh
echo "$2" >> "$TMPDIR/asked"
cat "$(dirname "$0")/programs/founding.toml" > "$TMPDIR/pack"
if [ "$7 $9 ${{10}}" = "--at --choose later" ]; then
  if [ "$8" = 7.3 ]; then exit {ends}; fi
  exit 1
fi
echo "{shown}"
exit 3
"""
ASKED = "  ducktape-found --node http://127.0.0.1:1 --at 7.3 --choose <id>"
FAILED = "The founding stopped: refused\n  ducktape-found --node http://127.0.0.1:1 --restart"
STOPPED = "The founding stopped: refused\n  ducktape-found --node http://127.0.0.1:1 --at 7.3 --open-desk"
MAKEFILE = """built = $(CARGO_TARGET_DIR)/wasm32-unknown-unknown/release
wasm-founding:
\tmkdir -p $(built)/founding
\tcat $(ANCHORS) > $(built)/founding/founding.toml
\ttar -C $(built) -czf $(built)/founding.tar.gz founding
"""
PACK = """#!/bin/sh
cat "$2/founding.toml" "$2/coordinators.toml" "$3" > "$1/programs-0.tar.zst"
echo '{"programs": "ab", "pack": "programs-0.tar.zst"}' > "$1/release.json"
"""


def packs():
    with tempfile.TemporaryDirectory() as temp:
        root = pathlib.Path(temp)
        needs, work = root / "needs", root / "work"
        script, listed, web = work / "programs" / "tools", work / "tools" / "release", needs / "web"
        for folder in (script, listed, web):
            folder.mkdir(parents=True)
        (work / "programs" / "Makefile").write_text(MAKEFILE)
        (script / "release-pack.sh").write_text(PACK)
        (script / "release-pack.sh").chmod(0o755)
        (listed / "anchors.toml").write_text("the programs, ")
        (listed / "coordinators.toml").write_text("the coordinators, ")
        for name, text in (("web.sha256", "0\n"), ("web-0.tar.zst", "the web app"), ("app.commit", "cd\n"), ("app.time", "7\n")):
            (web / name).write_text(text)
        git = ["git", "-C", str(work / "tools"), "-c", "user.name=a", "-c", "user.email=a@b"]
        for asked in (["init", "-q"], ["add", "."], ["commit", "-qm", "listed"]):
            subprocess.run([*git, *asked], check=True)
        env = {
            **os.environ, "NEEDS": str(needs), "WORK": str(work), "TMPDIR": temp,
            "ANCHORS": str(listed / "anchors.toml"), "COORDINATORS": str(listed / "coordinators.toml"),
        }
        subprocess.run([SCRIPT, "founding", str(needs / "founding")], env=env, check=True, stdout=subprocess.DEVNULL)
        (work / "programs" / "Makefile").unlink()
        subprocess.run([SCRIPT, "programs", str(root / "out")], env=env, check=True)
        return (root / "out" / "programs-0.tar.zst").read_text(), json.loads((root / "out" / "release.json").read_text())


def founds(shown, ends):
    with tempfile.TemporaryDirectory() as temp:
        root = pathlib.Path(temp)
        built = root / "needs" / "linux-x86_64"
        packed = root / "needs" / "programs"
        built.mkdir(parents=True)
        packed.mkdir()
        (built / "ducktape-linux-x86_64").write_text(NODE)
        (built / "ducktape-found-linux-x86_64").write_text(FOUND.format(shown=shown, ends=ends))
        (root / "founding.toml").write_text("this release")
        tar = subprocess.run(
            ["tar", "-C", temp, "-cf", "-", "./founding.toml"], check=True, stdout=subprocess.PIPE
        )
        pack = subprocess.run(["zstd", "-q"], input=tar.stdout, check=True, stdout=subprocess.PIPE)
        (packed / "programs-0.tar.zst").write_bytes(pack.stdout)
        env = {**os.environ, "NEEDS": str(root / "needs"), "TMPDIR": temp}
        ran = subprocess.run(
            [SCRIPT, "founds", str(root / "out")], env=env, capture_output=True, text=True
        )
        assert (root / "asked").read_text() == "http://127.0.0.1:1\n" * 2, ran.stderr
        assert (root / "pack").read_text() == "this release", ran.stderr
        assert (root / "node").read_text() == "start\nstop\n", ran.stderr
        return ran


packed, record = packs()
assert packed == "the programs, the coordinators, the web app", packed
assert (record["programs"], record["page"], record["page_time"]) == ("ab", "cd", 7), record
finished = founds(ASKED, ends=0)
assert finished.returncode == 0, finished.stderr
for shown, ends in ((ASKED, 1), (ASKED, 3), (FAILED, 0), (STOPPED, 0)):
    unfinished = founds(shown, ends)
    assert unfinished.returncode == 1, unfinished.stdout
    assert "nobody could found a network with this release" in unfinished.stderr
