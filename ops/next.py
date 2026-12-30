#!/usr/bin/env python3
"""A core goes first to the network that publishes it, and to others once that network runs it.
`motion NEEDS REPOSITORY COMMIT` prints the vote that gives the network the node and halo each platform's job built, short
of `previous`. `ran NODE CHANNEL COMMIT OUT` passes where that very core is the one the network of NODE voted for last, it has
signed as it with no validator gone back or away, and the dispatch says (DISPATCH_PAYLOAD) what others need it for, and
leaves in OUT CHANNEL's release.json, whose pack that core goes out beside, and the programs commit in it; `beside CHANNEL OFFERED COMMIT TIME OUT` hands on
that very pack, recorded for the core of COMMIT, so a release moves the core or what networks are founded with, never both;
`same NODE CHANNEL NEEDS` where what each platform's job built again is, byte for byte, what that vote named. Which core a
network runs is its valset's to say, never one node's. A core CHANNEL offers already passes both where the
dispatch names a commit of programs, which `ran` leaves alone: beside it goes a new pack, founding networks with that one. ops/README.md § A ducktape release."""
import contextlib
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

PLATFORMS = ("linux-x86_64", "linux-aarch64", "macos-aarch64")
BINARIES = {"node": "ducktape", "halo": "halo"}
READER = {"DUCKTAPE_PASSWORD": "the-reader-is-thrown-away"}
MADE_FROM = ("programs", "anchors", "codes", "page")


def got(url):
    return urllib.request.urlopen(urllib.request.Request(url, headers={"user-agent": "ducktape-release"})).read()


@contextlib.contextmanager
def valset(node, release):
    """Asks the network's valset with the `ducktape` the channel offers this computer, for a throwaway reader."""
    offered = release["binaries"]["linux-x86_64"]
    with tempfile.TemporaryDirectory(prefix="reader-") as scratch:
        ducktape, body = Path(scratch, "ducktape"), got(offered["url"])
        if hashlib.sha256(body).hexdigest() != offered["sha256"]:
            sys.exit(f"{offered['url']} is not the file the channel names")
        ducktape.write_bytes(body)
        ducktape.chmod(0o700)

        def said(*command):
            command = [ducktape, "--workspace", Path(scratch, "workspace"), "--node", node, *command]
            return subprocess.run(command, check=True, stdout=subprocess.PIPE, env=os.environ | READER).stdout

        def asked(query):
            (answered,) = json.loads(said("query", "valset", json.dumps(query))).values()
            return answered

        said("wallet", "new", "reader")
        yield asked


def built(needs, platform):
    """The blob a network keeps each of the platform's files as, and the file's length."""
    bodies = {role: Path(needs, platform, f"{binary}-{platform}").read_bytes() for role, binary in BINARIES.items()}
    return {role: (hashlib.sha256(b"core %d\0" % len(body) + body).hexdigest(), len(body)) for role, body in bodies.items()}


def motion(needs, repository, commit):
    platforms, inputs, executes = [], {}, set()
    for platform in PLATFORMS:
        files = {role: {"blob": {"sha256": blob}, "len": size} for role, (blob, size) in built(needs, platform).items()}
        platforms.append({"name": platform, **files})
        made = json.loads(Path(needs, platform, "source.json").read_text())
        executes.add(made["executes"])
        for name, value in made["inputs"].items():
            if inputs.setdefault(name, value) != value:
                sys.exit(f"the platforms were built with two values of {name}, and a vote names one")
    (newest,) = executes
    source = {
        "repository": repository,
        "commit": {"sha1": commit},
        "inputs": [{"name": name, "value": value} for name, value in sorted(inputs.items())],
        "executes": newest,
    }
    print(json.dumps({"core_update": {"platforms": platforms, "source": source}}))


def ran(node, channel, commit, out):
    release = json.loads(got(f"{channel}/release.json"))
    said, founds_with = os.environ.get("DISPATCH_PAYLOAD", "").strip(), Path(out, "programs.commit")
    if release["commit"] == commit:
        if not re.fullmatch("[0-9a-f]{40}", said):
            sys.exit("the channel offers this core already, so the dispatch makes a new pack beside it: its payload is the full commit of programs, held by main or by a branch stable/*, that new networks are founded with from now on, the newest whose founding.toml names no program stable-codes lacks and asks no op of one that its listed code doesn't know")
        founds_with.write_text(said + "\n")
        return
    with valset(node, release) as asked:
        turns = asked("turns") or {"source": None}
    voted = turns["source"] and turns["source"]["commit"]["sha1"]
    if voted != commit:
        sys.exit(f"the core this network voted for is {voted}, so {commit} is offered to nobody else: a dispatch of `next` builds it for this network")
    if turns["failed"]:
        sys.exit(f"a validator went back from core {commit}: {turns['failed']['why']}")
    if not turns["signed"] or turns["away"]:
        sys.exit(f"this network is still moving to core {commit}: a validator has yet to sign as it or to come back")
    if not said:
        sys.exit("say in the dispatch's payload what other networks need this core for: the hole it closes, what is broken for them, or that it is the finished one")
    founds_with.write_text(release["programs"] + "\n")
    Path(out, "release.json").write_text(json.dumps(release) + "\n")


def beside(channel, offered, commit, time, out):
    release = json.loads(Path(offered).read_text())
    pack = got(f"{channel}/{release['pack']}")
    digest = hashlib.sha256(pack).hexdigest()
    if release["pack"] != f"programs-{digest}.tar.zst":
        sys.exit(f"{channel} serves another file as {release['pack']}, the pack it names")
    made_from = {key: release[key] for made in MADE_FROM for key in (made, f"{made}_time")}
    record = {"commit": commit, "time": int(time), "pack": release["pack"], **made_from}
    Path(out, release["pack"]).write_bytes(pack)
    Path(out, "programs.sha256").write_text(digest + "\n")
    Path(out, "release.json").write_text(json.dumps(record) + "\n")


def same(node, channel, needs):
    release = json.loads(got(f"{channel}/release.json"))
    files = {f"{BINARIES[role]}-{platform}": blob for platform in PLATFORMS for role, (blob, _) in built(needs, platform).items()}
    offered = {binary["blob"] for kind in ("binaries", "halo") for binary in release[kind].values()}
    if offered.issuperset(files.values()):
        return
    with valset(node, release) as asked:
        core = asked({"core": {"version": asked("turns")["version"]}})
    voted = {platform[role]["blob"]["sha256"] for platform in core["platforms"] for role in BINARIES}
    others = [name for name, blob in files.items() if blob not in voted]
    if others:
        sys.exit(f"{', '.join(others)} came out as another file than the one this network voted for, so nobody has run it")


if __name__ == "__main__":
    {"motion": motion, "ran": ran, "beside": beside, "same": same}[sys.argv[1]](*sys.argv[2:])
