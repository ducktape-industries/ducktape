#!/usr/bin/env python3
"""What a network in use spends on its programs, day after day: `told` prints what its node tells at `/v1/health` now,
and `added` adds that, counted since the release before, to the newest release of the list `cost.py --releases` wrote,
prints the day beside the last one, and ends 1, as a day begins, where a kind of run or query that took a hundredth or
more of what all took cost twice its cheapest, on both of the last two days that are over.
ops/README.md § What a network's programs cost."""
import argparse
import json
import statistics
import sys
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

TWICE = 2
ENOUGH = 200
WORTH = 0.01
SHOWN = 15
CLIENTS = ("account", "halo", "network", "stranger")
WAITS = ("state_us", "blobs_us", "queries_us", "loading_us", "parking_us", "instances_us")
RUN, QUERY = "ms a run", "million fuel a query"
ROWS = {RUN: ("runs", 1e3), QUERY: ("queries", 1e6)}


def told(node):
    """A node from before it counted by kind refuses to be asked for that, and still tells what it has."""
    health = f"{node.rstrip('/')}/v1/health"
    headers = {"user-agent": "ducktape-cost"}
    answer = lambda asked: urllib.request.urlopen(urllib.request.Request(asked, headers=headers)).read().decode()
    try:
        return answer(f"{health}?counted=runs,queries")
    except urllib.error.HTTPError as refused:
        if refused.code != 400:
            raise
        return answer(health)


def kind(row):
    return f"{row['program']} {row['call']} {row['name']}"


def sums(health):
    applied = health["applied"]
    waited = lambda ran: sum(ran[wait] for wait in WAITS)
    of_a_client = lambda asked: asked["by"] in CLIENTS and asked["way"] == "once"
    runs = [ran for ran in applied["counted"]["runs"] if ran["program"]]
    queries = [asked for asked in health["queries"] if asked["program"] and of_a_client(asked)]
    return {
        "blocks": {"all": [applied[name] for name in ("blocks", "total_us", "executing_us", "committing_us")]},
        "runs": {kind(ran): [ran["runs"], ran["own_us"], waited(ran)] for ran in runs},
        "queries": {f"{kind(asked)} by {asked['by']}": [asked["queries"], asked["fuel"]] for asked in queries},
    }


def together(one, other, sign):
    of_both = lambda row, beside: [a + sign * b for a, b in zip(row, beside or [0] * len(row))]
    return {
        what: other[what] | {name: of_both(row, other[what].get(name)) for name, row in rows.items()}
        for what, rows in one.items()
    }


def one_costs(spent):
    one = lambda rows, unit: {of: sum(took) / count / unit for of, (count, *took) in rows.items() if count >= ENOUGH}
    return {what: one(spent[rows], unit) for what, (rows, unit) in ROWS.items()}


def worth(spent, what):
    """The kinds that took a hundredth or more of what all took: nobody would notice what a smaller one grows by."""
    took = {of: sum(row[1:]) for of, row in spent[ROWS[what][0]].items()}
    return {of for of, its in took.items() if its >= WORTH * sum(took.values())}


def on_both(pick, one, other):
    """What a kind costs one day is also what it was asked that day, so only two days in a row are believed."""
    of_both = lambda was, now: {of: pick(was[of], cost) for of, cost in now.items() if of in was}
    return {what: of_both(one[what], now) for what, now in other.items()}


def cheapest(least, one, other):
    cheaper = lambda was, now: was | {of: min(cost, was.get(of, cost)) for of, cost in now.items()}
    return {what: cheaper(least[what], now) for what, now in on_both(max, one, other).items()}


def grown(least, one, other):
    """What cost twice its cheapest on both of these days, the last two that are over, and the cheapest from then on."""
    kept, said = {}, []
    for what, now in on_both(min, one["costs"], other["costs"]).items():
        was, worthy = least[what], worth(one["spent"], what) & worth(other["spent"], what)
        times = {of: cost / was[of] for of, cost in now.items() if was.get(of)}
        everywhere = statistics.median_low(times.values()) if what == RUN and times else 1
        if everywhere >= TWICE:
            slowed = f"every kind of run takes about {everywhere:.1f} times what it did at its cheapest"
            said.append(f"{slowed}: look at the node, not at one of them")
            kept[what] = {of: cost * everywhere for of, cost in was.items()}
            continue
        over = {of: now[of] for of, more in times.items() if of in worthy and more >= TWICE * max(everywhere, 1)}
        said += [f"{of} costs {was[of]:.3g} → {cost:.3g} {what} since {one['day']}" for of, cost in over.items()]
        kept[what] = was | over
    return cheapest(kept, one["costs"], other["costs"]), said


def day_of(health, spent, now):
    """The day most of `spent` fell on, the last of what the node has told since it started."""
    until, started = health["tip"]["time_ms"], health["build"]["started_ms"]
    share = spent["blocks"]["all"][0] / max(now["blocks"]["all"][0], 1)
    middle = until - (until - started) * share / 2
    return datetime.fromtimestamp(middle / 1000, timezone.utc).date().isoformat()


def added(releases, health):
    """What the network spent on the day of `health`, the last day before it, and, as a day begins, what had grown."""
    network, started = health["network"], health["build"]["started_ms"]
    kept = [release for release in releases[:-1] if release.get("kinds", {}).get("network") == network]
    last, now = kept[-1]["kinds"] if kept else None, sums(health)
    spent = together(now, last["told"], -1) if last and last["started_ms"] == started else now
    day = day_of(health, spent, now)
    earlier = [release["kinds"] for release in kept if release["kinds"]["day"] != day]
    if last and last["day"] == day:
        spent = together(spent, last["spent"], 1)
        del kept[-1]["kinds"]
    said = []
    least = last["least"] if last else {RUN: {}, QUERY: {}}
    if last and last["day"] != day and len(earlier) > 1:
        least, said = grown(least, *earlier[-2:])
    if last:
        del last["told"], last["least"]
    used = {"network": network, "day": day, "started_ms": started, "told": now, "spent": spent}
    releases[-1]["kinds"] = used | {"costs": one_costs(spent), "least": least}
    return releases[-1]["kinds"], earlier[-1] if earlier else None, said


def table(used, before):
    spent, costs = used["spent"], used["costs"]
    blocks, total, executing, committing = spent["blocks"]["all"]
    a_block = lambda us: f"{us / max(blocks, 1) / 1e3:.3g}"
    of_it = f"{a_block(executing)} ms of it executing and {a_block(committing)} ms committing"
    lines = [f"{used['network']}, {used['day']}, {blocks} blocks: {a_block(total)} ms a block, {of_it}", ""]

    def cell(what, of):
        now, was = (kept.get(what, {}).get(of) for kept in (costs, before["costs"] if before else {}))
        return "" if now is None else f"{was:.3g} → {now:.3g}" if was else f"{now:.3g}"

    most = lambda rows: sorted(rows.items(), key=lambda row: sum(row[1][1:]), reverse=True)[:SHOWN]
    lines += [f"| what ran | runs a block | ms a block | {RUN} |", "|---|---|---|---|"]
    for of, (runs, *us) in most(spent["runs"]):
        lines.append(f"| {of} | {runs / max(blocks, 1):.2f} | {a_block(sum(us))} | {cell(RUN, of)} |")
    lines += ["", f"| what was asked | queries | {QUERY} |", "|---|---|---|"]
    lines += [f"| {of} | {queries} | {cell(QUERY, of)} |" for of, (queries, _) in most(spent["queries"])]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    does = parser.add_subparsers(dest="does", required=True)
    does.add_parser("told").add_argument("node", help="a node of the network, as a URL")
    adds = does.add_parser("added")
    adds.add_argument("told", type=Path, help="what `told` printed")
    adds.add_argument("releases", type=Path, help="the JSON list whose newest release this joins")
    asked = parser.parse_args()
    if asked.does == "told":
        print(told(asked.node))
        return
    health = json.loads(asked.told.read_text())
    if "queries" not in health:
        print(f"{health['network']}'s node is from before it told what each kind of run and query costs")
        return
    releases = json.loads(asked.releases.read_text())
    used, before, said = added(releases, health)
    asked.releases.write_text(json.dumps(releases, indent=1) + "\n")
    print(f"\n{table(used, before)}")
    if said:
        sys.exit("\n" + "\n".join(said))


if __name__ == "__main__":
    main()
