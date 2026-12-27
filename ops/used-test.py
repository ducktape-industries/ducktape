"""What a network's programs cost joins the newest release, a day at a time, counted since the node's last answer
and since its start where it started anew, and a program that comes to cost twice its cheapest is said once, by name,
unless the whole node slowed."""
import importlib.util
import pathlib

spec = importlib.util.spec_from_file_location("used", pathlib.Path(__file__).parent / "used.py")
used = importlib.util.module_from_spec(spec)
spec.loader.exec_module(used)

DAY = 86_400_000
WAITED = dict.fromkeys(used.WAITS, 0)


def health(day, started, blocks, runs, queries):
    ran = [WAITED | {"program": name, "runs": count, "own_us": us, "blobs_us": us} for name, (count, us) in runs.items()]
    asked = [{"program": name, "queries": count, "fuel": fuel} for name, (count, fuel) in queries.items()]
    whole = {"total_us": blocks * 9_000, "executing_us": blocks * 5_000, "committing_us": blocks * 3_000}
    answer = {"network": "pond", "build": {"started_ms": started}, "tip": {"time_ms": int(day * DAY)}, "queried": asked}
    return answer | {"applied": whole | {"blocks": blocks, "programs": ran}}


def release(releases, *told):
    releases.append({"version": str(len(releases) + 1)})
    day, before, said = used.added(releases, health(*told))
    return used.table(day, before), said


releases = [{"version": "measured before a node told this"}]
cheap = {"disk": (1_000, 1_000_000), "git": (1_000, 500_000), "rare": (3, 9)}
first, said = release(releases, 1, 5, 1_000, cheap, {"disk": (400, 800_000_000)})
assert said == [], said
assert "pond, 1970-01-02, 1000 blocks: 9 ms a block, 5 ms of it executing and 3 ms committing" in first, first
assert "| disk | 1.00 | 2 | 2 | 400 | 2 |" in first, first
assert "| rare | 0.00 | 1.8e-05 |  | 0 |  |" in first, first

dearer = {"disk": (3_000, 6_000_000), "git": (3_000, 1_500_000)}
second, said = release(releases, 2, 5, 3_000, dearer, {"disk": (800, 1_600_000_000)})
assert said == ["disk costs 2 → 5 ms a run"], said
assert "| disk | 1.00 | 5 | 2 → 5 | 400 | 2 → 2 |" in second, second
assert "| git | 1.00 | 1 | 1 → 1 | 0 |  |" in second, second

still = {"disk": (4_000, 8_500_000), "git": (4_000, 2_000_000)}
later, said = release(releases, 2.3, 5, 4_000, still, {"disk": (1_200, 5_600_000_000)})
assert said == ["disk costs 2 → 6 million fuel a query"], f"a growth is said once, and queries by themselves: {said}"
assert "3000 blocks" in later and "| disk | 1.00 | 5 | 2 → 5 | 800 | 2 → 6 |" in later, f"a day is whole: {later}"
assert [one.get("used", {}).get("day") for one in releases] == [None, "1970-01-02", None, "1970-01-03"]

older = health(3, 5, 1, {"disk": (1_000, 2_000)}, {})
del older["applied"]["programs"][0]["instances_us"]
assert used.sums(older)["runs"] == {"disk": [1_000, 2_000, 2_000]}, "a node that tells no instances apart is read"

anew = {"disk": (1_000, 2_500_000), "git": (1_000, 500_000), "young": (1_000, 500_000)}
latest, said = release(releases, 2.6, 7, 1_000, anew, {})
assert said == [] and "4000 blocks" in latest, f"a node that started anew adds to its day: {latest}"
assert "| young | 0.25 | 0.25 | 1 | 0 |  |" in latest, latest

_, said = release(releases, 4, 9, 1_000, {"disk": (1_000, 7_500_000), "git": (1_000, 1_500_000)}, {})
assert len(said) == 1 and said[0].startswith("every program takes about 3.0 times"), said
_, said = release(releases, 5, 9, 2_000, {"disk": (2_000, 15_000_000), "git": (2_000, 3_000_000)}, {})
assert said == [], said
