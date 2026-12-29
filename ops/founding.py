#!/usr/bin/env python3
"""Founds a network to its end with nobody to ask: `ops/founding.py NAME ducktape-found ...`, with the flags that say where. A question that takes several answers, as what each app may do on the computer, is answered with `all`, or with each it lists but those left out where the caller names some, and any other with `later`, as which AI the team works with. It ends as `ducktape-found` last did, so with `ASKS_ON` where the founding asks nothing it can answer so, or asks again what it was answered. It prints on stderr what the founding says."""
import re
import subprocess
import sys

ASKS_ON = 3


def answer(said, without):
    if "--choose <id>[,<id>...]" not in said:
        return "later"
    if not without:
        return "all"
    listed = re.findall(r"^  (\S+)  ", said.split("The founding asks: ", 1)[1], re.M)
    return ",".join(app for app in listed if app not in ("all", "later", *without))


def founded(name, asks, env=None, without=()):
    told, answered = ["--found", name, "--user", name], []
    while True:
        ran = subprocess.run(
            [*asks, *told], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env
        )
        print(ran.stdout, end="", file=sys.stderr, flush=True)
        question = re.search(r"^The founding asks: (.+)$", ran.stdout, re.M)
        at = re.search(r"--at (\S+) --choose ", ran.stdout)
        if ran.returncode != ASKS_ON or not question or not at or question[1] in answered:
            return ran.returncode
        answered.append(question[1])
        told = ["--at", at[1], "--choose", answer(ran.stdout, without)]


if __name__ == "__main__":
    sys.exit(founded(sys.argv[1], sys.argv[2:]))
