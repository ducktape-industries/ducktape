#!/usr/bin/env python3
"""The releases `release-ducktape.sh cost` measured before this one, as the newest check of that job which kept them did,
printed as the JSON list `cost.py --releases` joins: [] where none did. ops/README.md § What a release costs."""
import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path

ENV = os.environ | {"DUCKTAPE_PASSWORD": "the-reader-is-thrown-away"}


class Kept:
    def __init__(self, asked, workspace):
        self.asked, self.workspace = asked, workspace
        self.said("wallet", "new", "reader")

    def said(self, *command):
        command = [self.asked.ducktape, "--workspace", self.workspace, "--node", self.asked.node, *command]
        return subprocess.run(command, check=True, stdout=subprocess.PIPE, env=ENV).stdout

    def query(self, program, name, asks):
        (answered,) = json.loads(self.said("query", program, json.dumps({name: asks}))).values()
        return answered

    def listed(self, name, **asks):
        after = None
        while True:
            page = self.query(self.asked.ci, name, asks | {"repo": self.asked.repo, "page": {"after": after}})
            yield from page["items"]
            after = page["next"]
            if after is None:
                return

    def read(self, path):
        held, ended = b"", False
        while not ended:
            asks = {"at": None, "path": str(path), "offset": len(held), "len": 65536}
            part = self.query(self.asked.files, "read", asks)
            held, ended = held + bytes.fromhex(part["bytes"]), part["eof"]
        return held.decode()

    def newest(self):
        for run in reversed(list(self.listed("runs", event={"dispatch": {"event_type": self.asked.dispatch}}))):
            for check in self.listed("checks", commit=run["commit"]):
                ours = check["run"] == run["id"] and check["job"] == self.asked.job
                kept = ours and check["log"] and Path(check["log"]).parent / "out" / self.asked.kept
                if kept and self.query(self.asked.files, "stat", {"at": None, "path": str(kept)})["entry"]:
                    return self.read(kept)
        return "[]\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ducktape", help="the binary that asks")
    parser.add_argument("node", help="the node it asks, as a URL")
    parser.add_argument("--ci", required=True, help="the program whose checks the releases were measured in")
    parser.add_argument("--files", required=True, help="the program that holds what a check keeps")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--dispatch", required=True, help="the event type a release is dispatched as")
    parser.add_argument("--job", default="cost")
    parser.add_argument("--kept", default="costs.json", help="the file the job keeps")
    asked = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="reader-") as workspace:
        print(Kept(asked, workspace).newest(), end="")


if __name__ == "__main__":
    main()
