#!/usr/bin/env python3
"""A core goes first to the network that publishes it, and to others once that network runs it.
`motion NEEDS REPOSITORY COMMIT OUT` prints the vote that gives the network the node and halo each platform's job built, short
of `previous`, and leaves in OUT the Mac's as the signer's job signed them, which are the ones it names. `ran NODE CHANNEL COMMIT OUT` passes where that very core is the one the network of NODE voted for last, it has
signed as it with no validator gone back or away, and the dispatch says (DISPATCH_PAYLOAD) what others need it for, and
leaves in OUT CHANNEL's release.json, whose pack that core goes out beside, with what people of those networks do by hand added to it (`by_hand`, each step with the core it came with), and the programs commit in it; `beside CHANNEL OFFERED COMMIT TIME OUT` hands on
that very pack, recorded for the core of COMMIT, so a release moves the core or what networks are founded with, never both;
`same NODE CHANNEL NEEDS OUT` where what each platform's job built again is, byte for byte, what that vote named, a Mac's but
for its signature, which no build makes again: OUT gets the Mac's files as they were voted, which go out in place of the ones built. Which core a
network runs is its valset's to say, never one node's. A core CHANNEL offers already passes both where the
dispatch names a commit of programs, which `ran` leaves alone: beside it goes a new pack, founding networks with that one. ops/README.md § A ducktape release."""
import contextlib
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

PLATFORMS = ("linux-x86_64", "linux-aarch64", "macos-aarch64")
SIGNED, SIGNER = "macos-aarch64", "macos-sign"
BINARIES = {"node": "ducktape", "halo": "halo"}
READER = {"DUCKTAPE_PASSWORD": "the-reader-is-thrown-away"}
MADE_FROM = ("programs", "anchors", "codes", "page")
BY_HAND, NOTHING = "By hand:", re.compile(r"none\b(?!\s+of\b)|nothing(\.|\Z)", re.IGNORECASE)


def got(url):
    return urllib.request.urlopen(urllib.request.Request(url, headers={"user-agent": "ducktape-release"})).read()


@contextlib.contextmanager
def reader(node, release):
    """Asks the network with the `ducktape` the channel offers this computer, for a throwaway reader."""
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

        said("wallet", "new", "reader")
        yield said


def valset(said, query):
    (answered,) = json.loads(said("query", "valset", json.dumps(query))).values()
    return answered


def kept_as(file):
    """The blob a network keeps the file as."""
    body = file.read_bytes()
    return hashlib.sha256(b"core %d\0" % len(body) + body).hexdigest()


def compared(needs, built, other):
    """How `ducktape core compare` of the node just built says the two files stand."""
    with tempfile.TemporaryDirectory(prefix="compare-") as scratch:
        ducktape = shutil.copy(Path(needs, "linux-x86_64", "ducktape-linux-x86_64"), scratch)
        os.chmod(ducktape, 0o700)
        return subprocess.run([ducktape, "core", "compare", built, other], stdout=subprocess.PIPE, text=True).stdout.strip()


def motion(needs, repository, commit, out):
    platforms, inputs, executes = [], {}, set()
    for platform in PLATFORMS:
        files = {role: Path(needs, platform, f"{binary}-{platform}") for role, binary in BINARIES.items()}
        if platform == SIGNED:
            for role, built in files.items():
                files[role] = Path(shutil.copy(Path(needs, SIGNER, built.name), out))
                if compared(needs, built, files[role]) != "signed":
                    sys.exit(f"the signer's {built.name} is not the one built with a signature on it, so no vote names it")
        platforms.append({"name": platform, **{role: {"blob": {"sha256": kept_as(file)}, "len": file.stat().st_size} for role, file in files.items()}})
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


def by_hand(message):
    lines = [line.removeprefix(BY_HAND).strip() for line in message.splitlines() if line.startswith(BY_HAND)]
    return [line for line in lines if line]


def messages_between(offered, commit):
    def git(*asked):
        return subprocess.run(["git", *asked], check=True, stdout=subprocess.PIPE, text=True).stdout

    if git("rev-parse", "--is-shallow-repository").strip() == "true":
        git("fetch", "-q", "--no-tags", "--unshallow", "origin", commit)
    return [message.strip() for message in git("log", "--reverse", "--format=%B%x00", f"{offered}..{commit}").split("\0") if message.strip()]


def steps_since(offered, commit, said):
    """What people do by hand for the core of `commit` who run the one of `offered`, as each change between them and the dispatch say it."""
    messages = messages_between(offered, commit)
    silent = [message.splitlines()[0] for message in messages if not by_hand(message)]
    if silent and not by_hand(said):
        sys.exit(f"{len(silent)} changes since the core other networks have do not say what people do by hand for them, such as “{silent[-1]}”: read what they ask and say it in the dispatch's payload, on lines that begin `{BY_HAND}`, one a step, or `{BY_HAND} none`")
    today = datetime.now(timezone.utc)
    steps = [line for message in (*messages, said) for line in by_hand(message) if not NOTHING.match(line)]
    return [{"core": commit, "step": f"{today.day} {today:%B %Y}: {step}"} for step in steps]


def ran(node, channel, commit, out):
    release = json.loads(got(f"{channel}/release.json"))
    said, founds_with = os.environ.get("DISPATCH_PAYLOAD", "").strip(), Path(out, "programs.commit")
    if release["commit"] == commit:
        if not re.fullmatch("[0-9a-f]{40}", said):
            sys.exit("the channel offers this core already, so the dispatch makes a new pack beside it: its payload is the full commit of programs, held by main or by a branch stable/*, that new networks are founded with from now on, the newest whose founding.toml names no program stable-codes lacks and asks no op of one that its listed code doesn't know")
        founds_with.write_text(said + "\n")
        return
    with reader(node, release) as said_by:
        turns = valset(said_by, "turns") or {"source": None}
    voted = turns["source"] and turns["source"]["commit"]["sha1"]
    if voted != commit:
        sys.exit(f"the core this network voted for is {voted}, so {commit} is offered to nobody else: a dispatch of `next` builds it for this network")
    if turns["failed"]:
        sys.exit(f"a validator went back from core {commit}: {turns['failed']['why']}")
    if not turns["signed"] or turns["away"]:
        sys.exit(f"this network is still moving to core {commit}: a validator has yet to sign as it or to come back")
    if not said:
        sys.exit("say in the dispatch's payload what other networks need this core for: the hole it closes, what is broken for them, or that it is the finished one")
    asks = [*release.get("by_hand", []), *steps_since(release["commit"], commit, said)]
    founds_with.write_text(release["programs"] + "\n")
    Path(out, "release.json").write_text(json.dumps(release | {"by_hand": asks}, ensure_ascii=False) + "\n")


def beside(channel, offered, commit, time, out):
    release = json.loads(Path(offered).read_text())
    pack = got(f"{channel}/{release['pack']}")
    digest = hashlib.sha256(pack).hexdigest()
    if release["pack"] != f"programs-{digest}.tar.zst":
        sys.exit(f"{channel} serves another file as {release['pack']}, the pack it names")
    made_from = {key: release[key] for made in MADE_FROM for key in (made, f"{made}_time")}
    record = {"commit": commit, "time": int(time), "by_hand": release["by_hand"], "pack": release["pack"], **made_from}
    Path(out, release["pack"]).write_bytes(pack)
    Path(out, "programs.sha256").write_text(digest + "\n")
    Path(out, "release.json").write_text(json.dumps(record, ensure_ascii=False) + "\n")


def same(node, channel, needs, out):
    release = json.loads(got(f"{channel}/release.json"))
    offered = {f"{BINARIES[role]}-{platform}": binary for role, kind in (("node", "binaries"), ("halo", "halo")) for platform, binary in release[kind].items()}
    files = {platform: [Path(needs, platform, f"{binary}-{platform}") for binary in BINARIES.values()] for platform in PLATFORMS}
    signed = files.pop(SIGNED)
    built = {file.name: kept_as(file) for named in files.values() for file in named}
    with reader(node, release) as said:
        if all(offered[name]["blob"] == blob for name, blob in built.items()):
            named = {name: binary["blob"] for name, binary in offered.items()}
            held = lambda name: got(offered[name]["url"])
        else:
            core = valset(said, {"core": {"version": valset(said, "turns")["version"]}})
            named = {f"{binary}-{platform['name']}": platform[role]["blob"]["sha256"] for platform in core["platforms"] for role, binary in BINARIES.items()}
            held = lambda name: said("blob", "get", f"sha256:{named[name]}").partition(b"\0")[2]
        others = [name for name, blob in built.items() if blob != named[name]]
        for file in signed:
            voted = Path(out, file.name)
            voted.write_bytes(held(file.name))
            if kept_as(voted) != named[file.name] or compared(needs, file, voted) != "signed":
                others.append(file.name)
            Path(out, f"{file.name}.sha256").write_text(f"{hashlib.sha256(voted.read_bytes()).hexdigest()}  {file.name}\n")
    if others:
        sys.exit(f"{', '.join(others)} came out as another file than the one this network voted for, so nobody has run it")


if __name__ == "__main__":
    {"motion": motion, "ran": ran, "beside": beside, "same": same}[sys.argv[1]](*sys.argv[2:])
