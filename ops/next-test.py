"""`next.py ran` lets a core out only where it is the one the network's validators voted for last, they run it with nobody gone back or away and the dispatch says why, or where the channel offers it already and the dispatch names a commit of programs, and leaves the channel's release, with what people do by hand for the new core, and the programs commit in it for a new core, and that commit alone for the other; `next.py beside` hands on the very pack that release names, recorded for the new core; `next.py same` only the very files that vote or the channel names; and `next.py motion` names every platform's files as the network keeps them and what they were built from."""
import hashlib
import http.server
import json
import os
import pathlib
import subprocess
import tempfile
import threading
from datetime import datetime, timezone

SCRIPT = pathlib.Path(__file__).with_name("next.py")
FORGE, CHECKOUT = (tempfile.TemporaryDirectory() for _ in range(2))


def git(folder, *asked):
    named = {f"GIT_{who}_{what}": value for who in ("AUTHOR", "COMMITTER") for what, value in (("NAME", "core"), ("EMAIL", "core@example.org"))}
    return subprocess.run(["git", "-C", folder.name, *asked], env=os.environ | named, check=True, capture_output=True, text=True).stdout.strip()


def landed(message):
    git(FORGE, "commit", "-q", "--allow-empty", "-m", message)
    return git(FORGE, "rev-parse", "HEAD")


def checked_out(commit):
    """As a check gets it: a checkout that lacks what came before."""
    git(CHECKOUT, "fetch", "-q", "--depth", "1", "origin", commit)
    git(CHECKOUT, "checkout", "-q", "--detach", commit)


git(FORGE, "init", "-q", "-b", "main")
git(FORGE, "config", "uploadpack.allowAnySHA1InWant", "true")
OFFERED = landed("What networks run\n\nBy hand: only those who come from an earlier one do this.")
landed("A command of another name\n\nBy hand: a script calls `ducktape reach` where it called `ducktape halo`.\nBy hand: None of the services has to stop.")
SILENT = landed("A port is closed")
landed("A sum told beside its count\n\nBy hand: nothing. An older halo goes on as it is.")
VOTED = landed("Tests alone\n\nBy hand: none")
NEITHER = "c" * 40
git(CHECKOUT, "init", "-q")
git(CHECKOUT, "remote", "add", "origin", f"file://{FORGE.name}")
checked_out(VOTED)
EARLIER = {"core": OFFERED, "step": "1 May 2026: start the node again."}
PACK = b"what networks are founded with"
PACKED = {"pack": f"programs-{hashlib.sha256(PACK).hexdigest()}.tar.zst", "programs": "d" * 40, "anchors": "e" * 40, "codes": "f" * 40, "page": "0" * 40}
PACKED |= {"programs_time": 1, "anchors_time": 2, "codes_time": 3, "page_time": 4}
PLATFORMS = ("linux-x86_64", "linux-aarch64", "macos-aarch64")
CHANNEL = {"DUCKTAPE_PUBLISHED": "https://channel"}
WHY = "a stranger could stop a node\nBy hand: none"
DUCKTAPE = b"""#!/bin/sh
case "$4 $5 $6 $7" in
"$NODE wallet new reader") ;;
"$NODE query valset \\"turns\\"") echo "$TURNS" ;;
"$NODE query valset {\\"core\\": {\\"version\\": 23}}") echo "$CORE" ;;
*) exit 1 ;;
esac
"""


def blob(words):
    return hashlib.sha256(f"core {len(words)}\0{words}".encode()).hexdigest()


def named(words):
    return {"blob": {"sha256": blob(words)}, "len": len(words)}


def platforms(words=""):
    return [{"name": name, "node": named(f"{words}ducktape {name}"), "halo": named(f"{words}halo {name}")} for name in PLATFORMS]


def turns(**now):
    told = {"decision": 20, "version": 23, "signed": True, "failed": None, "away": [], "source": {"commit": {"sha1": VOTED}}}
    return json.dumps({"turns": told | now})


class Channel(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        at = f"http://{self.headers['host']}/ducktape"
        own = {"linux-x86_64": {"url": at, "sha256": hashlib.sha256(DUCKTAPE).hexdigest()}}
        binaries = {name: {"blob": blob(f"old ducktape {name}")} | own.get(name, {}) for name in PLATFORMS}
        halo = {name: {"blob": blob(f"old halo {name}")} for name in PLATFORMS}
        release = {"commit": OFFERED, "time": 5, "by_hand": [EARLIER], **PACKED, "binaries": binaries, "halo": halo}
        files = {"/ducktape": DUCKTAPE, "/release.json": json.dumps(release).encode(), f"/{PACKED['pack']}": PACK, "/another.tar.zst": PACK}
        self.send_response(200)
        self.end_headers()
        self.wfile.write(files[self.path])

    def log_message(self, *said):
        pass


def said(*asked, why="", turns=turns()):
    env = {"DISPATCH_PAYLOAD": why, "NODE": "http://node", "TURNS": turns, "CORE": json.dumps({"core": {"version": 23, "platforms": platforms()}})}
    ran = subprocess.run([SCRIPT, *asked], env=os.environ | env, cwd=CHECKOUT.name, capture_output=True, text=True)
    return ran.returncode, ran.stdout, ran.stderr


def refused(words, *asked, **told):
    ended, _, why = said(*asked, **told)
    assert ended == 1 and all(word in why for word in words) and "Traceback" not in why, why


def built(folder, words="", inputs={}, **other):
    for platform in PLATFORMS:
        out = folder / platform
        out.mkdir(parents=True)
        for binary in ("ducktape", "halo"):
            name = f"{binary}-{platform}"
            (out / name).write_text(other.get(name.replace("-", "_"), f"{words}{binary} {platform}"))
        (out / "source.json").write_text(json.dumps({"executes": 24, "inputs": CHANNEL | inputs.get(platform, {})}))
    return folder


with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Channel) as channel, tempfile.TemporaryDirectory() as temp:
    threading.Thread(target=channel.serve_forever, daemon=True).start()
    root, at = pathlib.Path(temp), ["http://node", f"http://127.0.0.1:{channel.server_port}"]
    offered, founds_with = root / "release.json", root / "programs.commit"
    for unnamed in ("", WHY, "main", NEITHER[:12]):
        refused(["full commit of programs", "stable-codes"], "ran", *at, OFFERED, temp, why=unnamed)
    assert not founds_with.exists()
    assert said("ran", *at, OFFERED, temp, why=NEITHER, turns=json.dumps({"turns": None})) == (0, "", ""), "nothing newer goes out, so nobody is asked"
    assert founds_with.read_text() == NEITHER + "\n"
    assert not offered.exists(), "a new pack goes out beside a core the channel offers"
    founds_with.unlink()
    assert said("ran", *at, VOTED, temp, why=WHY) == (0, "", "")
    assert founds_with.read_text() == PACKED["programs"] + "\n"
    founds_with.unlink()
    now = datetime.now(timezone.utc)
    today = f"{now.day} {now:%B %Y}: "
    new = ["a script calls `ducktape reach` where it called `ducktape halo`.", "None of the services has to stop."]
    asks = [EARLIER, *({"core": VOTED, "step": today + step} for step in new)]
    assert json.loads(offered.read_text())["by_hand"] == asks, "what each change asks goes below what the core before asked"
    handed = root / "programs"
    handed.mkdir()
    assert said("beside", at[1], offered, VOTED, "6", handed) == (0, "", "")
    assert (handed / PACKED["pack"]).read_bytes() == PACK
    assert (handed / "programs.sha256").read_text().split() == [hashlib.sha256(PACK).hexdigest()]
    assert json.loads((handed / "release.json").read_text()) == {"commit": VOTED, "time": 6, "by_hand": asks, **PACKED}, "only the core is another"
    offered.write_text(json.dumps(PACKED | {"pack": "another.tar.zst"}))
    refused(["another.tar.zst"], "beside", at[1], offered, VOTED, "6", handed)
    assert said("ran", *at, VOTED, temp, why="a port was open\nBy hand: open port 9100 yourself.") == (0, "", "")
    assert json.loads(offered.read_text())["by_hand"] == [*asks, {"core": VOTED, "step": today + "open port 9100 yourself."}]
    offered.unlink()
    founds_with.unlink()
    refused(["1 changes", "A port is closed", "By hand: none"], "ran", *at, VOTED, temp, why="a port was open")
    for why in ("", " \n"):
        refused(["what other networks need this core for"], "ran", *at, VOTED, temp, why=why)
    refused([VOTED, "`next`"], "ran", *at, NEITHER, temp, why=WHY)
    refused(["None"], "ran", *at, VOTED, temp, why=WHY, turns=json.dumps({"turns": None}))
    refused(["went back", "it hung"], "ran", *at, VOTED, temp, why=WHY, turns=turns(failed={"key": "aa", "why": "it hung"}))
    for moving in ({"signed": False}, {"away": [{"key": "aa", "decision": 20}]}):
        refused(["still moving"], "ran", *at, VOTED, temp, why=WHY, turns=turns(**moving))
    assert not offered.exists() and not founds_with.exists()
    first = built(root / "first", inputs={"macos-aarch64": {"DUCKTAPE_APPLE_TOOLS": "clang-1"}})
    assert said("same", *at, first) == (0, "", "")
    assert said("same", *at, built(root / "offered", "old "), turns=json.dumps({"turns": None})) == (0, "", "")
    refused(["halo-macos-aarch64 came out"], "same", *at, built(root / "other", halo_macos_aarch64="another halo"))
    channel.shutdown()

    ended, printed, told = said("motion", first, "duck://network/forge/core", NEITHER)
    assert ended == 0, told
    inputs = [{"name": "DUCKTAPE_APPLE_TOOLS", "value": "clang-1"}, {"name": "DUCKTAPE_PUBLISHED", "value": "https://channel"}]
    source = {"repository": "duck://network/forge/core", "commit": {"sha1": NEITHER}, "inputs": inputs, "executes": 24}
    assert json.loads(printed) == {"core_update": {"platforms": platforms(), "source": source}}
    apart = built(root / "apart", inputs={"macos-aarch64": {"DUCKTAPE_PUBLISHED": "https://another"}})
    refused(["DUCKTAPE_PUBLISHED"], "motion", apart, "duck://network/forge/core", NEITHER)
