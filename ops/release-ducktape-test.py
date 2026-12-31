"""A release's `codes` step fetches the codes its list names, `founding` hands on what programs' checkout built with them, `programs` packs that with the web app, builds nothing and records the commit of each thing the pack was made from, `founds` passes only when its own node, programs and ducktape-found finish a founding and then keeps what the network's node tells, which what counts it waits for, no job of a stable release starts before `ran` let that core out and none puts it out before `same` held its files to the ones that ran, `source` makes copies of the three repositories that plain git clones and takes a pinned commit from over static files, what is made of programs is made at the commit `ran` left, where it left the channel's release too `codes` and `founding` make nothing and `programs` hands on the pack that release names, and every job of the release wants a machine that may build what ships."""
import functools
import hashlib
import http.server
import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import threading
import tomllib

SCRIPT = pathlib.Path(__file__).with_name("release-ducktape.sh").resolve()
NODE = """#!/bin/sh
echo "$3" >> "$TMPDIR/node"
if [ "$3" = start ]; then echo '{"address": "http://127.0.0.1:1"}'; fi
"""
FOUND = """#!/bin/sh
echo "$2" >> "$TMPDIR/asked"
cat "$(dirname "$0")/programs/founding.toml" > "$TMPDIR/pack"
shift 6
case "$*" in
{answers}
esac
echo "nothing asked for $*"
exit 1
"""
NAMED = "--found check --user check"
APPS = """The founding asks: Let these apps do this on your computer?
  Choose what you allow.
  all  All of these 
  o/models  Models: use the internet 
  o/egress  Egress: use the internet 
  later  None of these yet 
Answer with:
  ducktape-found --node http://127.0.0.1:1 --at {at} --choose <id>[,<id>...]"""
AI = """The founding asks: Which AI will you work with?
  claude  Claude  (chosen)
  later  Choose later 
Answer with:
  ducktape-found --node http://127.0.0.1:1 --at 7.5 --choose <id>"""
FAILED = "The founding stopped: refused\n  ducktape-found --node http://127.0.0.1:1 --restart"
STOPPED = "The founding stopped: refused\n  ducktape-found --node http://127.0.0.1:1 --at 7.3 --open-desk"
MAKEFILE = """built = $(CARGO_TARGET_DIR)/wasm32-unknown-unknown/release
wasm-founding:
\tmkdir -p $(built)/founding
\tcat $(ANCHORS) $(RELEASED)/codes > $(built)/founding/founding.toml
\ttar -C $(built) -czf $(built)/founding.tar.gz founding
"""
REACHED = "http://127.0.0.1:7"
CARRIED = """import os, pathlib, sys
asked, listed, folder = sys.argv[1:]
pathlib.Path(folder).mkdir()
pathlib.Path(folder, "codes").write_text(f"{asked} from {os.environ['DUCKTAPE_NODE']}: {pathlib.Path(listed).read_text()}")
"""
PACK = """#!/bin/sh
cat "$2/founding.toml" "$2/coordinators.toml" "$3" > "$1/programs-0.tar.zst"
echo '{"programs": "ab", "pack": "programs-0.tar.zst"}' > "$1/release.json"
"""

OFFERED = "the pack the channel names"
CHANNEL = {"pack": f"programs-{hashlib.sha256(OFFERED.encode()).hexdigest()}.tar.zst", "commit": "an earlier core", "time": 1, "by_hand": [{"core": "an earlier core", "step": "1 May 2026: start the node again."}]}
CHANNEL |= {key: value for made in ("programs", "anchors", "codes", "page") for key, value in ((made, f"earlier {made}"), (f"{made}_time", 1))}


PLAIN = {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}


def git(folder, *asked, **dated):
    who = ["-c", "user.name=a", "-c", "user.email=a@b"]
    ran = subprocess.run(["git", "-C", folder, *who, *asked], env={**os.environ, **PLAIN, **dated}, check=True, capture_output=True, text=True)
    return ran.stdout.strip()


class Told(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(self.path.encode())

    def log_message(self, *said):
        pass


class ToldByAnOlderNode(Told):
    def do_GET(self):
        if "?" in self.path:
            self.send_error(400)
        else:
            super().do_GET()


def founds(answers, tells=Told):
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), tells) as node, tempfile.TemporaryDirectory() as temp:
        threading.Thread(target=node.serve_forever, daemon=True).start()
        root = pathlib.Path(temp)
        built = root / "needs" / "linux-x86_64"
        packed = root / "needs" / "programs"
        built.mkdir(parents=True)
        packed.mkdir()
        cases = "\n".join(f'"{told}") cat <<"SAID"\n{said}\nSAID\nexit {ends} ;;' for told, (said, ends) in answers.items())
        (built / "ducktape-linux-x86_64").write_text(NODE)
        (built / "ducktape-found-linux-x86_64").write_text(FOUND.format(answers=cases))
        (root / "founding.toml").write_text("this release")
        tar = subprocess.run(
            ["tar", "-C", temp, "-cf", "-", "./founding.toml"], check=True, stdout=subprocess.PIPE
        )
        pack = subprocess.run(["zstd", "-q"], input=tar.stdout, check=True, stdout=subprocess.PIPE)
        (packed / "programs-0.tar.zst").write_bytes(pack.stdout)
        reached = f"http://127.0.0.1:{node.server_port}"
        env = {**os.environ, "NEEDS": str(root / "needs"), "TMPDIR": temp, "DUCKTAPE_NODE": reached}
        ran = subprocess.run(
            [SCRIPT, "founds", str(root / "out")], env=env, capture_output=True, text=True
        )
        assert (root / "asked").read_text() == "http://127.0.0.1:1\n" * len(answers), ran.stderr
        assert (root / "pack").read_text() == "this release", ran.stderr
        assert (root / "node").read_text() == "start\nstop\n", ran.stderr
        node.shutdown()
        kept = root / "out" / "told.json"
        return ran, kept.read_text() if kept.exists() else None


class Served(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *said):
        pass


def commits_on(branch):
    def beside_main(programs):
        git(programs, "checkout", "-qb", branch)
        git(programs, "commit", "-q", "--allow-empty", "-m", "what main holds back")
        commit = git(programs, "rev-parse", "HEAD")
        git(programs, "checkout", "-q", "-")
        return commit
    return beside_main


def packs(offered=None, founds_with=lambda programs: git(programs, "rev-parse", "HEAD")):
    with tempfile.TemporaryDirectory() as temp:
        root = pathlib.Path(temp)
        needs, work, core = root / "needs", root / "work", root / "core"
        script, listed, web = work / "programs" / "tools", work / "tools" / "release", needs / "web"
        released = work / "stable-codes"
        for folder in (script, listed, web, released, core / "ops", needs / "ran", root / "channel"):
            folder.mkdir(parents=True)
        (released / "codes.toml").write_text("the released codes, ")
        (work / "tools" / "carried.py").write_text(CARRIED)
        (work / "programs" / "Makefile").write_text(MAKEFILE)
        (script / "release-pack.sh").write_text(PACK)
        (script / "release-pack.sh").chmod(0o755)
        (listed / "anchors.toml").write_text("the programs, ")
        (listed / "coordinators.toml").write_text("the coordinators, ")
        for name, text in (("web.sha256", "0\n"), ("web-0.tar.zst", "the web app"), ("app.commit", "cd\n"), ("app.time", "7\n")):
            (web / name).write_text(text)
        for name in (SCRIPT.name, "next.py"):
            shutil.copy(SCRIPT.with_name(name), core / "ops" / name)
        for repository in (work / "tools", released, core, work / "programs"):
            for asked in (["init", "-q"], ["add", "."], ["commit", "-qm", "listed"]):
                git(repository, *asked, GIT_COMMITTER_DATE="1792500000 +0000")
        commits = {made: git(repository, "rev-parse", "HEAD") for made, repository in (("anchors", work / "tools"), ("codes", released), ("commit", core))}
        (needs / "ran" / "programs.commit").write_text(founds_with(work / "programs") + "\n")
        (work / "programs" / "Makefile").write_text(MAKEFILE.replace("cat ", "echo -n 'newer programs, ' | cat - "))
        git(work / "programs", "commit", "-qam", "newer")
        forge = (work / "programs").rename(root / "forge")
        git(work, "clone", "-q", "--depth", "1", f"file://{forge}", "programs")
        if offered:
            (root / "channel" / offered["pack"]).write_text(OFFERED)
            (needs / "ran" / "release.json").write_text(json.dumps(offered))
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Served, directory=root / "channel")) as channel:
            threading.Thread(target=channel.serve_forever, daemon=True).start()
            env = {
                **os.environ, "NEEDS": str(needs), "WORK": str(work), "TMPDIR": temp,
                "ANCHORS": str(listed / "anchors.toml"), "COORDINATORS": str(listed / "coordinators.toml"),
                "CARRIED": str(work / "tools" / "carried.py"), "CODES": str(released / "codes.toml"), "DUCKTAPE_NODE": REACHED,
                "DUCKTAPE_PUBLISHED": f"http://127.0.0.1:{channel.server_port}",
            }
            for step, folder in (("codes", needs / "codes"), ("founding", needs / "founding"), ("programs", root / "out")):
                subprocess.run([core / "ops" / SCRIPT.name, step, folder], env=env, check=True, stdout=subprocess.DEVNULL)
            channel.shutdown()
        made = [file.name for step in ("codes", "founding") for file in (needs / step).iterdir()]
        (pack,) = (root / "out").glob("programs-*.tar.zst")
        return pack.read_text(), json.loads((root / "out" / "release.json").read_text()), commits, made


def source(founds_with=lambda earlier, newest: earlier):
    with tempfile.TemporaryDirectory() as temp:
        root = pathlib.Path(temp)
        env = {**os.environ, "NEEDS": str(root / "needs"), "WORK": temp, "TMPDIR": temp, **PLAIN}
        tips = {}
        for name in ("core", "programs", "app"):
            forge = root / "forge" / name
            forge.mkdir(parents=True)
            git(forge, "init", "-q", "-b", "main")
            for landed in ("first", "second"):
                (forge / "landed").write_text(f"{name} {landed}")
                git(forge, "add", ".")
                git(forge, "commit", "-qm", landed)
            git(root, "clone", "-q", "--depth", "1", f"file://{forge}", name)
            tips[name] = git(forge, "rev-parse", "HEAD~1"), git(forge, "rev-parse", "HEAD")
        history = {name: [newest, first] for name, (first, newest) in tips.items()}
        named = founds_with(*tips["programs"])
        (root / "needs" / "ran").mkdir(parents=True)
        (root / "needs" / "ran" / "programs.commit").write_text(named + "\n")
        (root / "core" / "ops").mkdir()
        script = root / "core" / "ops" / SCRIPT.name
        shutil.copy(SCRIPT, script)
        subprocess.run([script, "source", str(root / "out")], env=env, check=True)
        history["programs"] = history["programs"][history["programs"].index(named):]
        serves = functools.partial(Served, directory=root / "out")
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), serves) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            at = f"http://127.0.0.1:{server.server_port}/"
            for name, (first, _) in tips.items():
                git(root, "clone", "-q", at + name, f"cloned-{name}")
                assert git(root / f"cloned-{name}", "log", "--format=%H").split() == history[name]
                git(root, "init", "-q", f"pinned-{name}")
                pinned = root / f"pinned-{name}"
                git(pinned, "config", f"url.{at}.insteadOf", "duck://net/forge/")
                git(pinned, "fetch", "-q", f"duck://net/forge/{name}", f"+{first}:refs/commit/{first}")
                assert git(pinned, "show", f"{first}:landed") == f"{name} first"
            server.shutdown()


packed, record, commits, made = packs()
released = f"the programs, carried from {REACHED}: the released codes, the coordinators, the web app"
assert (packed, sorted(made)) == (released, ["codes.tar.gz", "founding.tar.gz"]), (packed, made)
assert (record["programs"], record["page"], record["page_time"]) == ("ab", "cd", 7), record
assert {made: record[made] for made in commits} == commits and record["codes_time"] == 1792500000, record
packed, *_ = packs(founds_with=commits_on("stable/round"))
assert packed == released, f"a branch stable/* founds networks while main holds something back: {packed}"
packed, record, commits, made = packs(offered=CHANNEL)
assert (packed, made) == (OFFERED, []), f"a new core goes out beside the pack the channel names: {packed}, {made}"
assert record == {**CHANNEL, "commit": commits["commit"], "time": 1792500000}, record
source()
source(founds_with=lambda earlier, newest: newest)
nowhere, unmerged = lambda *_: "0" * 40, commits_on("work/unmerged")
for made_of_programs in (lambda: packs(founds_with=nowhere), lambda: packs(founds_with=unmerged), lambda: source(founds_with=nowhere)):
    try:
        made_of_programs()
    except subprocess.CalledProcessError as refused:
        assert {"founding", "source"} & set(map(str, refused.cmd)), refused.cmd
    else:
        raise AssertionError("a commit that neither main nor a branch stable/* of programs holds founds nobody")
asked = {NAMED: (APPS.format(at="7.3"), 3), "--at 7.3 --choose all": (AI, 3)}
done = {**asked, "--at 7.5 --choose later": ("The network is made.", 0)}
finished, told = founds(done)
assert (finished.returncode, told) == (0, "/v1/health?counted=runs,queries\n"), (told, finished.stderr)
finished, told = founds(done, tells=ToldByAnOlderNode)
assert (finished.returncode, told) == (0, "/v1/health\n"), f"an older node holds no release back: {finished.stderr}"
finished, _ = founds({NAMED: (AI, 3), "--at 7.5 --choose later": ("The network is made.", 0)})
assert finished.returncode == 0, f"a founding that asks only for the AI is answered too: {finished.stderr}"
again = {NAMED: (APPS.format(at="7.3"), 3), "--at 7.3 --choose all": (APPS.format(at="7.5"), 3)}
stopped = {**asked, "--at 7.5 --choose later": ("The founding stopped: refused", 1)}
for ends_short in (again, stopped, {NAMED: (FAILED, 3)}, {NAMED: (STOPPED, 3)}):
    unfinished, _ = founds(ends_short)
    assert unfinished.returncode == 1, unfinished.stdout
    assert "nobody could found a network with this release" in unfinished.stderr
    assert list(ends_short.values())[-1][0] in unfinished.stderr, "what the founding said last is told"
workflows = SCRIPT.parent.parent / ".forge" / "workflows"
stable, first = (tomllib.loads((workflows / f"release-ducktape-{name}.toml").read_text())["jobs"] for name in ("stable", "next"))
needs = {job["id"]: job.get("needs", []) for job in stable}
waits = lambda job: {job}.union(*(waits(needed) for needed in needs[job]))
early = [job for job in needs if "ran" not in waits(job)]
assert not early, f"{early} would start for a core that is not to go out"
makes_of_programs = lambda job: any(given["path"] == "programs" for given in job.get("inputs", [])) and "release-ducktape.sh" in job["steps"][-1]
unread = [job["id"] for job in stable if makes_of_programs(job) and "ran" not in needs[job["id"]]]
assert not unread, f"{unread} make something of programs and are not handed the release `ran` left"
assert {"same", "founds"} <= set(needs["mirror"]) and "founds" in needs["cost"]
kinds = {job["id"]: job.get("outputs") for job in first if job["id"] != "motion"}
assert set(kinds.values()) == {"core"}, f"a network runs a node or halo from a blob of kind core alone: {kinds}"
may_build_what_ships = {"after-landing", "mac-release"}
for job in stable + first:
    wants = job.get("runs-on", [])
    ships = may_build_what_ships.intersection(wants)
    signs = any(label.startswith("sign:") for label in wants)
    anywhere = f"`{job['id']}` wants {wants}, which a machine kept for checks alone can take: a release's job wants one of {sorted(may_build_what_ships)}, or the signer"
    assert ships or signs, anywhere
