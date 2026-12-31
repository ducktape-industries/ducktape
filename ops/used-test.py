"""What each kind of run and query costs a network joins the newest release, a day at a time, counted since the node's
last answer and since its start where it started anew. A kind that cost twice its cheapest two days in a row is said
once, by name, when both are over, unless the whole node slowed or the kind takes next to nothing. One dear day is no
growth, one cheap day no measure, and kinds that came in other shares are neither, whatever a program's mean does. A node
from before it counted by kind is asked for what it has."""
import http.server
import importlib.util
import json
import pathlib
import subprocess
import sys
import tempfile
import threading

spec = importlib.util.spec_from_file_location("used", pathlib.Path(__file__).parent / "used.py")
used = importlib.util.module_from_spec(spec)
spec.loader.exec_module(used)

DAY = 86_400_000
WAITED = dict.fromkeys(used.WAITS, 0)


def of(kind):
    program, call, name = kind.split()
    return {"program": None if program == "gone" else program, "call": call, "name": name}


def health(told, started, blocks, runs, queries, unjudged=()):
    """What a node that started at `started` tells at `told`, both in days since 1970-01-01."""
    ran = [WAITED | of(kind) | {"runs": count, "own_us": us, "blobs_us": us} for kind, (count, us) in runs.items()]
    row = lambda kind, by, way, count, fuel: of(kind) | {"by": by, "way": way, "queries": count, "fuel": fuel}
    asked = [row(*kind.split(" by "), "once", *spent) for kind, spent in queries.items()]
    whole = {"total_us": blocks * 9_000, "executing_us": blocks * 5_000, "committing_us": blocks * 3_000}
    answer = {"network": "pond", "build": {"started_ms": int(started * DAY)}, "tip": {"time_ms": int(told * DAY)}}
    answer["queries"] = asked + [row(*one) for one in unjudged]
    return answer | {"applied": whole | {"blocks": blocks, "counted": {"runs": ran}}}


def release(releases, *told):
    releases.append({"version": str(len(releases) + 1)})
    day, before, said = used.added(releases, health(*told))
    return used.table(day, before), said


by_program = {"network": "pond", "day": "1970-01-01", "costs": {used.RUN: {"disk": 1}}}
releases = [{"version": "measured before a node told this"}, {"version": "told by program", "used": by_program}]
cheap = {"disk op put": (1_000, 1_000_000), "git op push": (1_000, 500_000)}
cheap |= {"disk op rare": (3, 9), "gone op #1": (900, 9)}
reads = {"disk query read by account": (400, 800_000_000)}
unjudged = [("disk query read", by, "once", 900, 9) for by in ("program", "node")]
unjudged += [("disk query read", "account", way, 900, 9) for way in ("standing", "rerun", "same")]
unjudged += [("gone query #1", "account", "once", 900, 9)]
first, said = release(releases, 1.9, 1, 1_000, cheap, reads, unjudged)
assert said == [], said
assert "pond, 1970-01-02, 1000 blocks: 9 ms a block, 5 ms of it executing and 3 ms committing" in first, first
assert "| disk op put | 1.00 | 2 | 2 |" in first, first
assert "| disk op rare | 0.00 | 1.8e-05 |  |" in first, first
assert "| disk query read by account | 400 | 2 |" in first, first
assert "None" not in first, f"what no program ran is no kind of any: {first}"
assert set(releases[-1]["kinds"]["spent"]["queries"]) == set(reads), "a client's queries for one answer are judged"

dearer = {"disk op put": (3_000, 6_000_000), "git op push": (3_000, 1_500_000)}
second, said = release(releases, 2.9, 1, 3_000, dearer, {"disk query read by account": (800, 1_600_000_000)})
assert said == [], said
assert "| disk op put | 1.00 | 5 | 2 → 5 |" in second, second
assert "| git op push | 1.00 | 1 | 1 → 1 |" in second, second
assert "| disk query read by account | 400 | 2 → 2 |" in second, second

still = {"disk op put": (4_000, 8_500_000), "git op push": (4_000, 2_000_000)}
later, said = release(releases, 2.95, 1, 4_000, still, {"disk query read by account": (1_200, 5_600_000_000)})
assert said == [], said
assert "3000 blocks" in later and "| disk op put | 1.00 | 5 | 2 → 5 |" in later, f"a day is whole: {later}"
assert "| disk query read by account | 800 | 2 → 6 |" in later, later
assert [one.get("kinds", {}).get("day") for one in releases] == [None, None, "1970-01-02", None, "1970-01-03"]
assert [name for name in ("told", "least") if name in releases[2]["kinds"]] == [], "only the newest day is counted from"
assert releases[1]["used"] == by_program

anew = {"disk op put": (1_000, 2_500_000), "git op push": (1_000, 500_000), "young op go": (1_000, 500_000)}
latest, said = release(releases, 2.99, 2.96, 1_000, anew, {})
assert said == [] and "4000 blocks" in latest, f"a node that started anew adds to its day: {latest}"
assert "| young op go | 0.25 | 0.25 | 1 |" in latest, latest


def spent(runs, queries, count=1_000):
    ran = {f"disk op {name}": (count, ms * count * 500) for name, ms in runs.items()}
    return ran, {f"disk query {name} by account": (count, fuel * count * 1_000_000) for name, fuel in queries.items()}


def told_on(days):
    """What is said of each day once it is over, given what a run of each kind costs in ms, a query in million fuel."""
    kept = []
    heard = [release(kept, day + 0.9, day, 1_000, *spent(*costs))[1] for day, costs in enumerate(days, 1)]
    over = len(days) + 1
    return heard[1:] + [release(kept, over + 0.1, over, 100, {}, {})[1]]


def of_one(*costs):
    """The days on which a kind of run that cost this is said, and what is said, beside two kinds that cost the same."""
    heard = told_on([({"put": ms, "get": 1, "cut": 1}, {}) for ms in costs])
    return {day: said for day, said in enumerate(heard, 1) if said}


assert of_one(10, 10, 50, 10, 10) == {}, "a day of heavy pushes, or of an upgrade's moves, is over the next day"
assert of_one(10, 10, 50, 10, 50, 10) == {}, "two dear days with one between them are two such days"
assert of_one(10, 10, 50, 40, 50) == {4: ["disk op put costs 10 → 40 ms a run since 1970-01-04"]}, "said, and once"
assert of_one(50, 50, 10, 50, 50, 50) == {}, "one cheap day is no measure of the days after it"
assert of_one(50, 50, 10, 10, 50, 50) == {6: ["disk op put costs 10 → 50 ms a run since 1970-01-06"]}, "it came back"
assert of_one(10, 10, 13, 17, 22, 29) == {6: ["disk op put costs 10 → 22 ms a run since 1970-01-06"]}, "it came slowly"
assert of_one(10, 10, 20, 20, 40, 40, 40) == {
    4: ["disk op put costs 10 → 20 ms a run since 1970-01-04"],
    6: ["disk op put costs 20 → 40 ms a run since 1970-01-06"],
}, "what doubles again is said again"

assert of_one(10, 10, 500, 20, 45, 45, 45) == {
    4: ["disk op put costs 10 → 20 ms a run since 1970-01-04"],
    6: ["disk op put costs 20 → 45 ms a run since 1970-01-06"],
}, "the next days are held to what was said, not to the one day it was seen on"

asked = [({}, {"read": fuel}) for fuel in (2, 2, 6, 6)]
dear = "disk query read by account costs 2 → 6 million fuel a query since 1970-01-04"
assert told_on(asked) == [[], [], [], [dear]]

trifles = [({"put": 10, "tag": ms}, {"read": 20, "name": ms}) for ms in (0.02, 0.02, 0.08, 0.08, 0.5, 0.5)]
assert told_on(trifles) == [[]] * 5 + [
    [
        "disk op tag costs 0.02 → 0.5 ms a run since 1970-01-06",
        "disk query name by account costs 0.02 → 0.5 million fuel a query since 1970-01-06",
    ]
], "what takes next to nothing is said once it takes more, from where it was"

evening = []
quiet, busy = ({"put": 10, "get": 1, "cut": 1}, {}), ({"put": 90, "get": 1, "cut": 1}, {})
heard = [release(evening, day + 0.9, day, 1_000, *spent(*quiet)) for day in (1, 2)]
heard += [release(evening, 3.9, 3.8, 1_000, *spent(*busy)), release(evening, 4.05, 3.92, 1_000, *spent(*busy))]
assert evening[-1]["kinds"]["day"] == "1970-01-04", "told after midnight, spent before it"
heard += [release(evening, 4.2, 4.1, 1_000, *spent(*busy)), release(evening, 4.9, 4.3, 9_000, *spent(*quiet, 9_000))]
heard += [release(evening, 5.9, 5, 1_000, *spent(*quiet))]
assert [said for _, said in heard] == [[]] * 7, f"no day is judged before it is over: {heard}"

slowed = told_on([({"put": 2 * by, "get": by, "cut": by}, {}) for by in (1, 1, 3, 3, 3)])
assert slowed[:3] == [[], [], []] and slowed[4] == [], slowed
assert len(slowed[3]) == 1 and slowed[3][0].startswith("every kind of run takes about 3.0 times"), slowed

lighter = (50, 1), (50, 1), (10, 3), (150, 3), (150, 3)
light = told_on([({"put": ms, "get": by, "cut": by}, {}) for ms, by in lighter])
assert [len(said) for said in light] == [0, 0, 0, 1, 0], f"what slowed with the node is not named after it: {light}"
own = told_on([({"put": ms, "get": by, "cut": by}, {}) for ms, by in ((10, 1), (10, 1), (90, 3), (90, 3), (90, 3))])
assert own[4] == ["disk op put costs 30 → 90 ms a run since 1970-01-05"], f"one that slowed more than the node: {own}"


def shares(started, light, heavy):
    runs = {"disk op put": (light, light * 500), "disk query put": (heavy, heavy * 50_000)}
    light_asked, heavy_asked = (light, light * 300_000), (heavy, heavy * 19_000_000)
    asked = {"notes query page by account": light_asked, "notes query search by account": heavy_asked}
    return 1_000, runs, asked | {"notes query page by stranger": heavy_asked}


days = []
for day, mostly_heavy in enumerate((False, False, True, True), 1):
    light, heavy = (300, 9_000) if mostly_heavy else (9_000, 300)
    mixed, said = release(days, day + 0.9, day, *shares(day, light, heavy))
    assert said == [], f"the same kinds in other shares are no growth: {said}"
assert "| disk query put | 9.00 | 900 | 100 → 100 |" in mixed, mixed
assert "| notes query search by account | 9000 | 19 → 19 |" in mixed, mixed

older = health(1, 1, *shares(1, 9_000, 300))
del older["queries"], older["applied"]["counted"]
with tempfile.TemporaryDirectory() as folder:
    told, listed = pathlib.Path(folder) / "told.json", pathlib.Path(folder) / "costs.json"
    told.write_text(json.dumps(older)), listed.write_text("[{}]")
    adds = [sys.executable, spec.origin, "added", told, listed]
    ran = subprocess.run(adds, check=True, capture_output=True, text=True)
    assert "from before" in ran.stdout and listed.read_text() == "[{}]", ran.stdout


class Tells(http.server.BaseHTTPRequestHandler):
    knows = True

    def do_GET(self):
        self.send_response(200 if self.knows or "?" not in self.path else 400)
        self.end_headers()
        self.wfile.write(self.path.encode())

    def log_message(self, *said):
        pass


class ToldByAnOlderNode(Tells):
    knows = False


for tells, asked in ((Tells, "/v1/health?counted=runs,queries"), (ToldByAnOlderNode, "/v1/health")):
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), tells) as node:
        threading.Thread(target=node.serve_forever, daemon=True).start()
        assert used.told(f"http://127.0.0.1:{node.server_port}/") == asked
        node.shutdown()
