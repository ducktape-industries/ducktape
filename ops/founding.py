#!/usr/bin/env python3
"""Founds a network to its end with nobody to ask: `ops/founding.py NAME ducktape-found ...`, with the flags that say where. A question that takes several answers, as an earlier pack asks which apps may work on the computer, is answered with `all`, and any other with `later`, as which AI the team works with. It ends as `ducktape-found` last did, so with `ASKS_ON` where the founding asks nothing it can answer so, or asks again what it was answered. It prints on stderr what the founding says."""
import re
import subprocess
import sys

ASKS_ON = 3


def answer(said):
    return "all" if "--choose <id>[,<id>...]" in said else "later"


def founded(name, asks, env=None):
    told, answered = ["--found", name, "--user", name], []
    while True:
        ran = subprocess.run(
            [*asks, *told], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env
        )
        print(ran.stdout, end="", file=sys.stderr, flush=True)
        # A `ducktape-found` built before task 3574 heads it `The founding asks:`.
        question = re.search(r"^(?:Setup|The founding) asks: (.+)$", ran.stdout, re.M)
        at = re.search(r"--at (\S+) --choose ", ran.stdout)
        if ran.returncode != ASKS_ON or not question or not at or question[1] in answered:
            return ran.returncode
        answered.append(question[1])
        told = ["--at", at[1], "--choose", answer(ran.stdout)]


if __name__ == "__main__":
    sys.exit(founded(sys.argv[1], sys.argv[2:]))
