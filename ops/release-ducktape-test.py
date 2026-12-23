"""A release's `founds` step passes only when its own node hears its own ducktape-found."""
import os
import pathlib
import subprocess
import tempfile

SCRIPT = pathlib.Path(__file__).with_name("release-ducktape.sh").resolve()
NODE = """#!/bin/sh
echo "$3" >> "$TMPDIR/node"
echo '{"address": "http://127.0.0.1:1"}'
"""


def founds(ends):
    with tempfile.TemporaryDirectory() as temp:
        root = pathlib.Path(temp)
        built = root / "needs" / "linux-x86_64"
        built.mkdir(parents=True)
        (built / "ducktape-linux-x86_64").write_text(NODE)
        found = f'#!/bin/sh\necho "$2" > "$TMPDIR/asked"\nexit {ends}\n'
        (built / "ducktape-found-linux-x86_64").write_text(found)
        env = {**os.environ, "NEEDS": str(root / "needs"), "TMPDIR": temp}
        ran = subprocess.run(
            [SCRIPT, "founds", str(root / "out")], env=env, capture_output=True, text=True
        )
        assert (root / "asked").read_text() == "http://127.0.0.1:1\n", ran.stderr
        assert (root / "node").read_text() == "start\nstop\n", ran.stderr
        return ran


heard = founds(3)
assert heard.returncode == 0, heard.stderr
for ends in (0, 1):
    turned_away = founds(ends)
    assert turned_away.returncode == 1, turned_away.stdout
    assert "nobody could found a network with this release" in turned_away.stderr
