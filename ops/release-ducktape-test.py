"""A release's `founds` step passes only when its own node, programs and ducktape-found finish a founding."""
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


finished = founds(ASKED, ends=0)
assert finished.returncode == 0, finished.stderr
for shown, ends in ((ASKED, 1), (ASKED, 3), (FAILED, 0), (STOPPED, 0)):
    unfinished = founds(shown, ends)
    assert unfinished.returncode == 1, unfinished.stdout
    assert "nobody could found a network with this release" in unfinished.stderr
