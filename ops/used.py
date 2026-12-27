#!/usr/bin/env python3
"""What a network in use spends on its programs, day after day: `told` prints what its node tells at `/v1/health` now,
and `added` adds that, counted since the release before, to the newest release of the list `cost.py --releases` wrote,
prints the day beside the last one, and ends 1 where a program costs twice what it did at its cheapest. ops/README.md
§ What a network's programs cost."""
import argparse
import json
import statistics
import sys
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

TWICE = 2
ENOUGH = 200
SHOWN = 15
WAITS = ("state_us", "blobs_us", "queries_us", "loading_us", "parking_us", "instances_us")
RUN, QUERY = "ms a run", "million fuel a query"


def told(node):
    asked = urllib.request.Request(f"{node.rstrip('/')}/v1/health", headers={"user-agent": "ducktape-cost"})
    return urllib.request.urlopen(asked).read().decode()


def sums(health):
    applied = health["applied"]
    waited = lambda ran: sum(ran.get(wait, 0) for wait in WAITS)
    return {
        "blocks": {"all": [applied[name] for name in ("blocks", "total_us", "executing_us", "committing_us")]},
        "runs": {ran["program"]: [ran["runs"], ran["own_us"], waited(ran)] for ran in applied["programs"]},
        "queries": {asked["program"]: [asked["queries"], asked["fuel"]] for asked in health["queried"]},
    }


def together(one, other, sign):
    of_both = lambda row, beside: [a + sign * b for a, b in zip(row, beside or [0] * len(row))]
    return {
        what: other[what] | {name: of_both(row, other[what].get(name)) for name, row in rows.items()}
        for what, rows in one.items()
    }


def one_costs(spent):
    runs = [(program, count, own + waited) for program, (count, own, waited) in spent["runs"].items()]
    queries = [(program, count, fuel) for program, (count, fuel) in spent["queries"].items()]
    one = lambda rows, unit: {program: spent / count / unit for program, count, spent in rows if count >= ENOUGH}
    return {RUN: one(runs, 1e3), QUERY: one(queries, 1e6)}


def grown(least, costs):
    kept, said = {}, []
    for what, now in costs.items():
        was = least.get(what, {})
        times = {program: cost / was[program] for program, cost in now.items() if was.get(program)}
        everywhere = statistics.median_low(times.values()) if what == RUN and times else 1
        if everywhere >= TWICE:
            slowed = f"every program takes about {everywhere:.1f} times what it did at its cheapest"
            said.append(f"{slowed}: look at the node, not at one of them")
            kept[what] = was | now
            continue
        over = {program: now[program] for program, more in times.items() if more >= TWICE * max(everywhere, 1)}
        said += [f"{program} costs {was[program]:.3g} → {cost:.3g} {what}" for program, cost in over.items()]
        kept[what] = was | {program: min(cost, was.get(program, cost)) for program, cost in now.items()} | over
    return kept, said


def added(releases, health):
    """What the network spent on the day of `health`, the last day before it, and what came to cost twice."""
    network, started = health["network"], health["build"]["started_ms"]
    day = datetime.fromtimestamp(health["tip"]["time_ms"] / 1000, timezone.utc).date().isoformat()
    kept = [release for release in releases[:-1] if release.get("used", {}).get("network") == network]
    last, now = kept[-1]["used"] if kept else None, sums(health)
    spent = together(now, last["told"], -1) if last and last["started_ms"] == started else now
    earlier = [release["used"] for release in kept if release["used"]["day"] != day]
    if last and last["day"] == day:
        spent = together(spent, last["spent"], 1)
        del kept[-1]["used"]
    costs = one_costs(spent)
    least, said = grown(last["least"] if last else {}, costs)
    used = {"network": network, "day": day, "started_ms": started, "told": now, "spent": spent, "costs": costs}
    releases[-1]["used"] = used | {"least": least}
    return releases[-1]["used"], earlier[-1] if earlier else None, said


def table(used, before):
    spent, costs = used["spent"], used["costs"]
    blocks, total, executing, committing = spent["blocks"]["all"]
    a_block = lambda us: f"{us / max(blocks, 1) / 1e3:.3g} ms"
    of_it = f"{a_block(executing)} of it executing and {a_block(committing)} committing"
    lines = [f"{used['network']}, {used['day']}, {blocks} blocks: {a_block(total)} a block, {of_it}", ""]
    lines += [f"| program | runs a block | ms a block | {RUN} | queries | {QUERY} |", "|---|---|---|---|---|---|"]

    def cell(what, program):
        now, was = (kept.get(what, {}).get(program) for kept in (costs, before["costs"] if before else {}))
        return "" if now is None else f"{was:.3g} → {now:.3g}" if was else f"{now:.3g}"

    whole = lambda program: sum(spent["runs"][program][1:])
    for program in sorted(spent["runs"], key=whole, reverse=True)[:SHOWN]:
        runs, asked = spent["runs"][program][0] / max(blocks, 1), spent["queries"].get(program, [0])[0]
        cells = [f"{runs:.2f}", f"{whole(program) / max(blocks, 1) / 1e3:.3g}", cell(RUN, program), str(asked)]
        lines.append(f"| {program} | " + " | ".join([*cells, cell(QUERY, program)]) + " |")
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
    if "applied" not in health:
        print(f"{health['network']}'s node is from before it told what each program costs")
        return
    releases = json.loads(asked.releases.read_text())
    used, before, said = added(releases, health)
    asked.releases.write_text(json.dumps(releases, indent=1) + "\n")
    print(f"\n{table(used, before)}")
    if said:
        sys.exit("\n" + "\n".join(said))


if __name__ == "__main__":
    main()
