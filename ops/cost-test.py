"""A release's cost is shown beside the newest release measured on the same machine and joins the list of all of them, and that list is read from the newest release whose `cost` check kept it, whether or not that check passed, page by page. What a process asked to write is told beside what its disk was charged for it. What a computer's owner lets each program do is read from halo's own answer. The network it founds may reach out, as any does, so its links are closed as soon as it is founded, and nothing of another network comes while it is measured."""
import importlib.util
import json
import os
import pathlib
import subprocess
import sys
import tempfile

OPS = pathlib.Path(__file__).parent
ANSWERS = """#!{python}
import json, pathlib, sys
workspace, does = pathlib.Path(sys.argv[2]), sys.argv[5:]
if does[0] == "wallet":
    (workspace / does[2]).touch()
    sys.exit()
if not (workspace / "reader").exists():
    sys.exit("no wallet")
(asks, asked), = json.loads(does[2]).items()
page = lambda items, more: {{asks: {{"items": items, "next": more}}}}
first = not asked.get("page", {{}}).get("after")
runs = {{1: "aa", 2: "bb", 3: "cc"}}
checks = {{
    "aa": [(1, "cost", "passed", "/old/log")],
    "bb": [(2, "founds", "passed", "/no/log"), (9, "cost", "passed", "/other/log"), (2, "cost", "passed", "/kept/log")],
    "cc": [(3, "cost", "cancelled", None), (3, "cost", "failed", "/failed/log")],
}}
if asks == "runs":
    some = [1, 2] if first else [3]
    print(json.dumps(page([{{"id": run, "commit": runs[run]}} for run in some], "02" if first else None)))
elif asks == "checks":
    ours = [dict(zip(("run", "job", "state", "log"), check)) for check in checks[asked["commit"]]]
    print(json.dumps(page(ours[:1] if first else ours[1:], "01" if first else None)))
elif asks == "stat":
    print(json.dumps({{"stat": {{"entry": asked["path"] == {holds!r} or None}}}}))
else:
    held = {{{holds!r}: b'["measured before"]\\n'}}[asked["path"]]
    part = held[asked["offset"]:][:7]
    print(json.dumps({{"contents": {{"bytes": part.hex(), "eof": asked["offset"] + 7 >= len(held)}}}}))
"""

spec = importlib.util.spec_from_file_location("cost", OPS / "cost.py")
cost = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cost)


def measured(version, machine, disk, **asked):
    spent = {"cpu_percent": 1.5, "own_mb": 200, "disk_kb_per_s": disk, **asked}
    relay = {"links": 8, "bytes_a_second_a_link": 43.2}
    rows = {"node, founded": spent, "that halo, started again": spent}
    return {"version": version, "machine": machine, "programs": ["compute"], "rows": rows, "relay": relay}


def earlier(holds):
    with tempfile.TemporaryDirectory() as temp:
        node = pathlib.Path(temp) / "ducktape"
        node.write_text(ANSWERS.format(python=sys.executable, holds=holds))
        node.chmod(0o755)
        asked = ["--ci", "ci", "--files", "files", "--repo", "core", "--dispatch", "stable"]
        ran = [sys.executable, OPS / "earlier-costs.py", node, "http://127.0.0.1:1", *asked]
        return json.loads(subprocess.run(ran, check=True, stdout=subprocess.PIPE).stdout)


for holds in ("/kept/out/costs.json", "/failed/out/costs.json"):
    assert earlier(holds) == ["measured before"], holds

before = [measured("1", "ours", 1400), measured("2", "another", 90)]
kept, beside = cost.joined(before, measured("3", "ours", 250, asked_kb_per_s=12))
assert [one["version"] for one in kept] == ["1", "2", "3"]
assert beside["version"] == "1"
assert cost.joined([], measured("1", "ours", 1400))[1] is None
shown = cost.table(kept[-1], beside)
assert "A node nobody uses asks to write 1.1 GB a day; its disk writes 123.9 → 22.1 GB." in shown, shown
again = cost.table(measured("4", "ours", 250, asked_kb_per_s=24), kept[-1])
assert "asks to write 1.1 → 2.1 GB a day; its disk writes 22.1 → 22.1 GB." in again, again
rows = cost.listed(kept).splitlines()
assert len(rows) == 5, rows
assert rows[-1] == "| 3 | 1.5 | 200 | 22.12 | 1.062 | 1.5 | 200 | 43.2 | ours |", rows
assert rows[-3] == "| 1 | 1.5 | 200 | 123.9 |  | 1.5 | 200 | 43.2 | ours |", "a release measured before what it asked was counted"


class Answered(cost.Network):
    """A network whose halo says of each program on a computer what `programs` holds, in the shape `Does` answers."""

    def __init__(self, programs):
        self.programs = programs

    def account(self, *asked):
        return json.dumps({"does": {"height": 7, "next": None, "programs": self.programs}})


stands, idle = {"program": "o/egress", "stands": {"id": 3}}, {"program": "o/screen", "stands": None}
yes = {"asks": ["http"], "may": ["http"]}
assert Answered([{**stands, **yes}, {**idle, **yes}]).placed_on("ab") == {"o/egress": ["http"]}
assert Answered([stands, idle]).placed_on("ab") == {"o/egress": None}, "a halo from before it kept a yes for each program"

with tempfile.TemporaryDirectory() as folder:
    linked = Answered([])
    linked.home = linked.release = pathlib.Path(folder)
    linked.account = lambda *asked: "0a0b\n" if asked == ("encode", "crosspond", "close_all") else sys.exit(f"asked {asked}")
    (linked.release / "ducktape").write_text('#!/bin/sh\necho "$1 $2 $3 $4 $5" > "$2/voted"; cat "$6" >> "$2/voted"\n')
    (linked.release / "ducktape").chmod(0o755)
    linked.links_with_nobody(folder)
    voted = (pathlib.Path(folder) / "voted").read_bytes()
    assert voted == f"--workspace {folder} vote role crosspond\n".encode() + b"\x0a\x0b", voted

ASKS = """The founding asks: Let these apps do this on your computer?
  Choose what you allow.
  all  All of these\x20
  o/models  Models: use the internet\x20
  o/egress  Egress: use the internet\x20
  o/secrets  Secrets: keep keys\x20
  later  None of these yet\x20
Answer with:
  ducktape-found --node http://127.0.0.1:1 --at 7.3 --choose <id>[,<id>...]"""
found = f"""import sys
if sys.argv[1] == "--found":
    print({ASKS!r})
    sys.exit({cost.founding.ASKS_ON})
sys.exit(sys.argv[1:] != ["--at", "7.3", "--choose", "all"])"""
assert cost.founding.founded("cost", [sys.executable, "-c", found]) == 0
assert cost.founding.answer(ASKS.replace("[,<id>...]", "")) == "later"

with tempfile.NamedTemporaryFile() as kept:
    before = cost.spent(os.getpid())
    kept.write(bytes(3 * cost.MB))
    kept.flush()
    assert cost.spent(os.getpid())["asked"] - before["asked"] >= 3 * cost.MB
