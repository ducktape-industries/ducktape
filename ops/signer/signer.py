#!/usr/bin/env python3
# The signer: a forge CI runner of its own account whose labels are signing capabilities (sign:<identity>). It claims a check forge queues for it, checks from the network alone that its commit is on an allowed branch, that its run's steps are that commit's own and its inputs are what a trusted builder's passed check put, runs its own pinned tool for the operation the check names, and reports the signed outputs with a signature record. Once forge or files holds what it put, Taken ends its bundles' custody.
# The keys stay with the tools on the machine it runs on (a keychain); it never runs a check's commands or its commit's code. signer-test.py tests it; README.md says how to install it.
import base64
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from pathlib import Path

FORGE = "ducktape-industries/forge"
FILES = "ducktape-industries/files"
CONVERSATIONS = "ducktape-industries/conversations"
CHAT = "ducktape-industries/chat"
BLOBS = "blobs"
IDENTITY = "identity"
CHUNK = "chunk"
CHUNK_SIZE = 1 << 20
PACK = "pack"
PUBLISH = "publish.json"
USER_KEY = "ducktape-user-key-v1:"
USER_KEY_LEN = 16 + 12 + 24 + 32 + 32 + 16
PUBKEY_AT = 16 + 12 + 24
OUTPUT = "output"
FOLLOW_PAUSE = 5
STOPPED = "the signer stopped while it held this check; no outputs were recorded for it"
BROKE = "the signer failed while it held this check; its own log says why, and no outputs were recorded for it"
CHECK_STATES = ("queued", "running", "passed", "failed", "errored", "superseded", "waiting", "skipped")
READ_AT_THEIR_COMMIT = ("push", "dispatch", "manual")
HASHES = {"sha256": (0, 32), "sha1": (1, 20)}
ENV_NAME = re.compile(r"[A-Z][A-Z0-9_]*")
NODE_DOWN = re.compile(r"the node failed \(5\d\d\)|the node is not reachable")


class Refused(Exception):
    def __init__(self, sentence):
        super().__init__(sentence)
        self.sentence = sentence


def say(event, **fields):
    words = " ".join(f"{name}={value}" for name, value in fields.items())
    print(f"event={event} {words}".strip(), file=sys.stderr, flush=True)


def u8(value):
    return bytes([value])


def u32(value):
    return value.to_bytes(4, "little")


def u64(value):
    return value.to_bytes(8, "little")


def borsh_bytes(data):
    return u32(len(data)) + data


def borsh_text(value):
    return borsh_bytes(value.encode())


def borsh_vec(items):
    return u32(len(items)) + b"".join(items)


def borsh_option(value, encode):
    return b"\x00" if value is None else b"\x01" + encode(value)


def blob_id(text):
    kind, _, digest = text.partition(":")
    known = HASHES.get(kind)
    if known is None or not re.fullmatch(r"[0-9a-f]+", digest) or len(digest) != 2 * known[1]:
        raise Refused(f"{text} is not a blob id")
    return u8(known[0]) + bytes.fromhex(digest)


def forge_claim(check):
    return u8(40) + u64(check)


def forge_report(check, state, summary):
    return u8(41) + u64(check) + u8(CHECK_STATES.index(state)) + borsh_text(summary) + b"\x00"


def forge_outputs(check, files):
    return u8(42) + u64(check) + borsh_vec([borsh_text(path) + blob_id(blob) + u64(size) for path, blob, size in files])


def outputs_blobs(payload):
    reader = Reader(payload)
    if reader.u8() != 42:
        return []
    reader.u64()
    return [blob for _, blob, _ in reader.vec(lambda: (reader.text(), reader.blob(), reader.u64()))]


def blobs_taken(blobs):
    return u8(2) + borsh_vec([blob_id(blob) for blob in blobs])


def forge_check(check):
    return u8(42) + u64(check)


def forge_queued(account, after):
    return u8(45) + u64(account) + borsh_option(after, borsh_bytes) + b"\x00"


def forge_needs(check):
    return u8(46) + u64(check)


def forge_check_outputs(check):
    return u8(47) + u64(check)


def identity_of_key(key):
    return u8(0) + borsh_bytes(key)


def public_key(line):
    text = line.strip()
    body = text.removeprefix(USER_KEY)
    blob = base64.b64decode(body + "=" * (-len(body) % 4), altchars=b"-_", validate=True) if text.startswith(USER_KEY) else b""
    if len(blob) != USER_KEY_LEN:
        raise Refused(f"the key is not a {USER_KEY} key")
    return blob[PUBKEY_AT : PUBKEY_AT + 32]


def forge_ref_names(repo, prefix):
    return u8(16) + borsh_text(repo) + borsh_text(prefix) + b"\x00\x00"


def forge_push(repo, request, pack):
    return u8(4) + borsh_text(repo) + borsh_bytes(request) + borsh_option(pack, blob_id)


def files_head():
    return u8(0)


def files_commit(base, message, files):
    puts = [
        u8(0) + borsh_text(path) + u8(0) + u32(0) + u8(1) + u64(size) + borsh_vec([blob_id(chunk) for chunk in chunks])
        for path, size, chunks in files
    ]
    return u8(1) + borsh_option(base, blob_id) + borsh_text(message) + borsh_vec(puts)


def conversations_post(room, under, message_id, text):
    anchor = [] if under is None else [borsh_text("message") + borsh_text(str(under))]
    return u8(1) + borsh_text(CHAT) + borsh_text("room") + borsh_text(room) + borsh_vec(anchor) + borsh_text(message_id) + borsh_text(text)


def git_hash(commit):
    return hashlib.sha1 if len(commit) == 40 else hashlib.sha256


def tag_object(commit, name, tagger, time_s, message):
    head = f"object {commit}\ntype commit\ntag {name}\ntagger {tagger} {time_s} +0000\n\n"
    return (head + message.rstrip("\n") + "\n").encode()


def tag_oid(commit, body):
    return git_hash(commit)(f"tag {len(body)}\0".encode() + body).hexdigest()


def one_object_pack(commit, body):
    size, header = len(body), []
    first = (4 << 4) | (size & 0x0F)
    size >>= 4
    while size:
        header.append(first | 0x80)
        first = size & 0x7F
        size >>= 7
    header.append(first)
    pack = b"PACK" + u32be(2) + u32be(1) + bytes(header) + zlib.compress(body)
    return pack + git_hash(commit)(pack).digest()


def valid_ref_name(name):
    rest = name.removeprefix("refs/")
    if rest == name or not rest:
        return False
    if any(byte < 0x20 or byte == 0x7F or byte in b" ~^:?*[\\" for byte in name.encode()):
        return False
    if ".." in name or "@{" in name or name.endswith(("/", ".")):
        return False
    return all(part and not part.startswith(".") and not part.endswith(".lock") for part in rest.split("/"))


def u32be(value):
    return value.to_bytes(4, "big")


def pkt_line(text):
    data = text.encode()
    return f"{len(data) + 4:04x}".encode() + data


def forge_compares(repo, commit, refs):
    revision_oid = u8(1) + borsh_text(commit)
    return u8(26) + borsh_text(repo) + revision_oid + borsh_vec([u8(0) + borsh_bytes(ref) for ref in refs])


class Reader:
    def __init__(self, data):
        self.data = data
        self.at = 0

    def take(self, count):
        piece = self.data[self.at : self.at + count]
        if len(piece) != count:
            raise Refused("a reply ended early")
        self.at += count
        return piece

    def u8(self):
        return self.take(1)[0]

    def u32(self):
        return int.from_bytes(self.take(4), "little")

    def u64(self):
        return int.from_bytes(self.take(8), "little")

    def bytes(self):
        return self.take(self.u32())

    def text(self):
        return self.bytes().decode()

    def option(self, read):
        return read() if self.u8() else None

    def vec(self, read):
        return [read() for _ in range(self.u32())]

    def blob(self):
        tag = self.u8()
        for name, (index, size) in HASHES.items():
            if index == tag:
                return f"{name}:{self.take(size).hex()}"
        raise Refused(f"a reply names hash kind {tag}")

    def check(self):
        row = {"id": self.u64(), "run": self.u64(), "repo": self.text(), "commit": self.text(), "workflow": self.text(), "attempt": self.u32()}
        job = {"id": self.text(), "runs_on": self.vec(self.text), "image": self.text(), "steps": self.vec(self.text)}
        job["env"] = dict(self.vec(lambda: (self.text(), self.text())))
        self.vec(lambda: (self.text(), self.text())), self.vec(self.text)
        job["runners"] = self.vec(self.u64)
        state = self.u8()
        row["job"] = job
        row["state"] = CHECK_STATES[state] if state < len(CHECK_STATES) else f"state {state}"
        row["claimant"] = self.option(self.u64)
        row["reporter"] = self.option(self.principal)
        self.u64(), self.option(self.u64), self.option(self.u64), self.text(), self.option(self.text), self.option(self.text)
        return row

    def principal(self):
        match self.u8():
            case 0:
                return self.u64()
            case 1:
                return "root"
            case tag:
                raise Refused(f"a reply names principal {tag}")

    def page(self, read):
        self.u64()
        return self.vec(read), self.option(self.bytes)

    def revision(self):
        return self.u8(), self.bytes()

    def tally(self):
        match self.u8():
            case 0:
                self.text(), self.text(), self.option(self.text), self.u64()
                commits_the_branch_lacks = self.u64()
                self.u8()
                return {"lacks": commits_the_branch_lacks}
            case 1:
                return {"refused": self.text()}
            case tag:
                raise Refused(f"a reply names tally {tag}")


class Ran:
    def __init__(self, code, out, err):
        self.code, self.out, self.err = code, out, err


def run(argv, stdin=None, env=None):
    done = subprocess.run(argv, input=stdin, capture_output=True, env=env)
    return Ran(done.returncode, done.stdout, done.stderr.decode(errors="replace").strip())


def failed(ran):
    return ran.err or ran.out.decode(errors="replace").strip() or f"exited {ran.code}"


def node_down(ran):
    return ran.code not in (0, None) and NODE_DOWN.search(ran.err) is not None


def receipt(ran):
    text = ran.out.decode(errors="replace").strip()
    applied = re.match(r"preconfirmed applied", text)
    rejected = re.match(r"preconfirmed rejected (\w+): (.*)", text, re.S)
    if ran.code == 0 and applied:
        return "applied", "", ""
    if ran.code == 0 and rejected:
        return "rejected", rejected.group(1), rejected.group(2).strip()
    return "failed", "", ran.err or text or f"ducktape exited {ran.code}"


class Following:
    def __init__(self, argv, env):
        self.argv = argv
        self.env = env
        self.why = None

    def __iter__(self):
        with tempfile.TemporaryFile() as err:
            process = subprocess.Popen(self.argv, stdout=subprocess.PIPE, stderr=err, env=self.env)
            with process.stdout:
                yield from process.stdout
            code = process.wait()
            err.seek(0)
            said = err.read().decode(errors="replace").strip()
        self.why = said or f"exited {code}"


class Network:
    def __init__(self, ducktape, keys):
        self.ducktape = ducktape
        self.keys = keys

    def env(self):
        return dict(
            os.environ,
            DUCKTAPE_USER_KEY=str(self.keys / "key"),
            DUCKTAPE_PASSWORD=(self.keys / "password").read_text().strip(),
            NO_COLOR="1",
        )

    def key(self):
        return public_key((self.keys / "key").read_text())

    def query(self, program, request):
        return run([*self.ducktape, "query", program, "--raw"], stdin=request, env=self.env())

    def read(self, program, query):
        return run([*self.ducktape, "query", program, json.dumps(query)], env=self.env())

    def submit(self, program, payload):
        with tempfile.TemporaryDirectory() as temp:
            file = Path(temp) / "op"
            file.write_bytes(payload)
            return run([*self.ducktape, "submit", program, str(file), "--preconfirm"], env=self.env())

    def put(self, paths, kind):
        return run([*self.ducktape, "blob", "put", "--kind", kind, "--wait", *map(str, paths)], env=self.env())

    def blob(self, blob):
        return run([*self.ducktape, "blob", "get", blob], env=self.env())

    def follow(self, program):
        return Following([*self.ducktape, "changes", program], self.env())


class Signer:
    def __init__(self, network, config, home):
        self.network = network
        self.labels = tuple(config["labels"])
        self.builders = set(config["builders"])
        self.repos = config["repos"]
        self.tools = config["tools"]
        self.publishing = config.get("publish", {})
        self.account = None
        self.home = home
        self.pending = home / "pending.json"
        self.claimed = home / "claimed.json"
        self.logs = home / "logs"
        self.wake = threading.Event()
        self.pause = time.sleep
        self.unsent = 0
        self.unpulled = 0

    def steadily(self, doing, call):
        unsteady = 0
        while True:
            ran = call()
            if not node_down(ran):
                if unsteady:
                    say("signer_steadied", doing=doing, attempts=unsteady + 1)
                return ran
            unsteady += 1
            if unsteady == 1:
                say("signer_unsteady", doing=doing, detail=json.dumps(failed(ran)))
            self.pause(FOLLOW_PAUSE)

    def asked(self, program, request, what, tag, steady=True):
        ask = lambda: self.network.query(program, request)
        ran = self.steadily(f"{program} {what}", ask) if steady else ask()
        if ran.code != 0:
            raise Refused(f"{program} did not answer {what}: {failed(ran)}")
        reader = Reader(ran.out)
        if reader.u8() != tag:
            raise Refused(f"{program} answered {what} with another reply")
        return reader

    def sent(self, program, payload):
        outcome, reason, sentence = receipt(self.network.submit(program, payload))
        if outcome == "rejected":
            say("signer_refused", program=program, reason=reason, detail=json.dumps(sentence))
        return outcome, sentence

    def taken(self, blobs):
        if not blobs:
            return
        outcome, reason, sentence = receipt(self.network.submit(BLOBS, blobs_taken(blobs)))
        if outcome != "applied":
            say("signer_untaken", blobs=len(blobs), reason=reason or outcome, detail=json.dumps(sentence))

    def written(self, path, text):
        self.home.mkdir(parents=True, exist_ok=True)
        fresh = path.with_name(path.name + ".new")
        fresh.write_text(text)
        os.replace(fresh, path)

    def owed(self):
        try:
            return json.loads(self.pending.read_text())
        except FileNotFoundError:
            return []

    def owe(self, payloads):
        self.written(self.pending, json.dumps(payloads))

    def send_owed(self):
        left, why = [], None
        for payload in self.owed():
            if left:
                left.append(payload)
                continue
            data = bytes.fromhex(payload)
            outcome, why = self.sent(FORGE, data)
            if outcome == "failed":
                left.append(payload)
            elif outcome == "applied":
                self.taken(outputs_blobs(data))
        self.owe(left)
        if left:
            self.unsent += 1
            if self.unsent == 1:
                say("signer_unsent", owed=len(left), detail=json.dumps(why))
        elif self.unsent:
            say("signer_sent", attempts=self.unsent + 1)
            self.unsent = 0
        return not left

    def resume(self):
        try:
            self.settle()
        except Refused as refusal:
            say("signer_unsettled", detail=json.dumps(refusal.sentence))

    def holds(self, check, steady=True):
        reader = self.asked(FORGE, forge_check(check), "Check", 39, steady=steady)
        reader.u64()
        row = reader.option(reader.check)
        return row is not None and row["state"] == "running" and row["claimant"] == self.account

    def relinquished(self, check, work):
        if self.holds(check):
            return False
        say("signer_released", check=check)
        self.claimed.unlink(missing_ok=True)
        shutil.rmtree(work, ignore_errors=True)
        return True

    def settle(self):
        try:
            check = json.loads(self.claimed.read_text())
        except FileNotFoundError:
            return
        held = self.holds(check, steady=False)
        shutil.rmtree(self.home / "work" / str(check), ignore_errors=True)
        say("signer_settled", check=check, held=held)
        if held:
            self.report(check, "errored", STOPPED)
        else:
            self.claimed.unlink(missing_ok=True)

    def follow(self):
        unheard = 0
        while True:
            following = self.network.follow(FORGE)
            self.wake.set()
            heard, height = False, None
            for line in following:
                if not heard and unheard:
                    say("signer_followed", attempts=unheard + 1)
                    unheard = 0
                heard = True
                at = line.split(b"\t", 1)[0]
                if at != height:
                    height = at
                    self.wake.set()
            if heard or not unheard:
                say("signer_unfollowed", heard=heard, detail=json.dumps(following.why))
            if not heard:
                unheard += 1
                self.pause(FOLLOW_PAUSE)

    def identify(self):
        try:
            key = self.network.key()
        except (OSError, ValueError, Refused) as error:
            say("signer_unkeyed", detail=json.dumps(f"keys/key is not a key this signer reads: {error}"))
            return False
        unasked = 0
        while True:
            try:
                reader = self.asked(IDENTITY, identity_of_key(key), "OfKey", 0, steady=False)
                break
            except Refused as refusal:
                unasked += 1
                if unasked == 1:
                    say("signer_unidentified", detail=json.dumps(refusal.sentence))
                self.pause(FOLLOW_PAUSE)
        self.account = reader.option(reader.u64)
        if self.account is None:
            say("signer_unkeyed", detail=json.dumps(f"identity names no account for key {key.hex()}"))
            return False
        say("signer_identified", account=self.account, attempts=unasked + 1)
        return True

    def serve(self):
        if not self.identify():
            return
        self.resume()
        threading.Thread(target=self.follow, daemon=True).start()
        while True:
            self.wake.wait()
            self.wake.clear()
            self.pull()

    def queued(self):
        checks, after = [], None
        while True:
            reader = self.asked(FORGE, forge_queued(self.account, after), "Queued", 42, steady=False)
            reader.u64()
            items, after = reader.page(reader.check)
            checks.extend(items)
            if after is None:
                return checks

    def pull(self):
        try:
            if not self.send_owed():
                return
            self.settle()
            queued = self.queued()
            if self.unpulled:
                say("signer_pulled", attempts=self.unpulled + 1)
                self.unpulled = 0
            covered = [check for check in queued if set(check["job"]["runs_on"]) <= set(self.labels)]
            for check in sorted(covered, key=lambda check: check["id"]):
                self.written(self.claimed, json.dumps(check["id"]))
                outcome, reason, sentence = receipt(self.network.submit(FORGE, forge_claim(check["id"])))
                if outcome == "applied":
                    self.signed(check)
                    if self.owed():
                        return
                    continue
                if outcome == "failed":
                    say("signer_unclaimed", check=check["id"], reason=outcome, detail=json.dumps(sentence))
                    return
                self.claimed.unlink(missing_ok=True)
                if reason != "wrong_state":
                    say("signer_unclaimed", check=check["id"], reason=reason or outcome, detail=json.dumps(sentence))
                    return
        except Refused as refusal:
            self.unpulled += 1
            if self.unpulled == 1:
                say("signer_unpulled", detail=json.dumps(refusal.sentence))

    def signed(self, check):
        try:
            self.sign(check)
        except Exception as error:
            say("signer_broke", check=check["id"], error=json.dumps(repr(error)))
            shutil.rmtree(self.home / "work" / str(check["id"]), ignore_errors=True)
            self.report(check["id"], "errored", BROKE)

    def report(self, check, state, summary, files=()):
        payloads = []
        if files:
            payloads.append(forge_outputs(check, list(files)).hex())
        payloads.append(forge_report(check, state, summary).hex())
        self.owe(self.owed() + payloads)
        self.claimed.unlink(missing_ok=True)
        self.send_owed()

    def operation(self, check):
        steps = check["job"]["steps"]
        if len(steps) != 1 or steps[0] not in self.tools:
            raise Refused(f"a signing check names one operation, one of {', '.join(sorted(self.tools))}; this one's steps are {steps}")
        operation = steps[0]
        policy = self.repos.get(check["repo"], {}).get(operation)
        if policy is None:
            raise Refused(f"this signer does not {operation} for repo {check['repo']}")
        if isinstance(policy, dict):
            channel = check["job"]["env"].get("CHANNEL")
            if channel not in policy:
                raise Refused(f"{operation} names a channel in CHANNEL, one of {', '.join(sorted(policy))}, not {channel!r}")
            policy = policy[channel]
        return operation, policy

    def reachable(self, check, branches):
        refs = [f"refs/heads/{branch}".encode() for branch in branches]
        reader = self.asked(FORGE, forge_compares(check["repo"], check["commit"], refs), "Compares", 23)
        reader.u64(), reader.text()
        compared = reader.vec(lambda: (reader.revision(), reader.tally()))
        if [revision for revision, _ in compared] != [(0, ref) for ref in refs]:
            raise Refused(f"forge answered Compares for other branches than {', '.join(branches)}")
        tallies = [(branch, tally) for branch, (_, tally) in zip(branches, compared)]
        for branch, tally in tallies:
            if tally.get("lacks") == 0:
                return branch
        refusals = [f"forge could not count {branch}: {tally['refused']}" for branch, tally in tallies if "refused" in tally]
        raise Refused("; ".join([f"commit {check['commit']} is on none of {check['repo']}'s {', '.join(branches)}", *refusals]))

    def steps_of_the_commit(self, check):
        asked = {"run": {"id": check["run"]}}
        ran = self.steadily(f"{FORGE} Run", lambda: self.network.read(FORGE, asked))
        if ran.code != 0:
            raise Refused(f"{FORGE} did not answer Run {check['run']}: {failed(ran)}")
        try:
            event = json.loads(ran.out)["run"]["run"]["event"]
            started_by = event if isinstance(event, str) else next(iter(event))
        except (ValueError, KeyError, TypeError, StopIteration) as error:
            raise Refused(f"{FORGE} did not say what started run {check['run']}: {error!r}") from None
        if started_by not in READ_AT_THEIR_COMMIT:
            raise Refused(f"run {check['run']} was started by `{started_by}`: only the steps of a run started by {', '.join(READ_AT_THEIR_COMMIT)} are known to be those of its commit")

    def inputs(self, check, root):
        reader = self.asked(FORGE, forge_needs(check["id"]), "Needs", 43)
        reader.u64()
        needs = reader.vec(lambda: (reader.text(), reader.option(reader.u64)))
        if not needs:
            raise Refused("a signing check needs the check that built what it signs")
        taken = []
        for job, met in needs:
            if met is None:
                raise Refused(f"needs `{job}`, which no passed check met")
            reader = self.asked(FORGE, forge_check(met), "Check", 39)
            reader.u64()
            built = reader.option(reader.check)
            same = built is not None and (built["commit"], built["run"]) == (check["commit"], check["run"])
            if not same or built["state"] != "passed":
                raise Refused(f"`{job}`'s check {met} is not a passed check of this run at {check['commit']}")
            trusted = self.builders | {self.account}
            if built["reporter"] not in trusted:
                raise Refused(f"`{job}`'s check {met} was reported by account {built['reporter']}, no builder this signer trusts")
            reader = self.asked(FORGE, forge_check_outputs(met), "CheckOutputs", 44)
            reader.u64()
            row = reader.option(lambda: (reader.principal(), reader.vec(lambda: (reader.text(), reader.blob(), reader.u64()))))
            if row is None or row[0] not in trusted:
                raise Refused(f"`{job}`'s check {met} has no outputs a trusted builder recorded")
            for path, blob, size in row[1]:
                parts = path.split("/")
                if any(part in ("", ".", "..") for part in parts) or "/" in job:
                    raise Refused(f"`{job}`'s output {path!r} would land outside its folder")
                got = self.steadily(f"fetch blob {blob}", lambda: self.network.blob(blob))
                if got.code != 0:
                    raise Refused(f"blob {blob} was not fetched: {failed(got)}")
                if f"sha256:{hashlib.sha256(got.out).hexdigest()}" != blob:
                    raise Refused(f"blob {blob} came back with other bytes than its id names")
                _, _, data = got.out.partition(b"\0")
                if len(data) != size:
                    raise Refused(f"blob {blob} holds {len(data)} bytes, not the {size} its outputs row says")
                target = root.joinpath(job, *parts)
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(data)
                taken.append({"job": job, "check": met, "path": path, "blob": blob, "sha256": hashlib.sha256(data).hexdigest()})
        return taken

    def sign(self, check):
        work = self.home / "work" / str(check["id"])
        shutil.rmtree(work, ignore_errors=True)
        try:
            operation, branches = self.operation(check)
            branch = self.reachable(check, branches)
            self.steps_of_the_commit(check)
            inputs = self.inputs(check, work / "inputs")
        except Refused as refusal:
            say("signer_refused_check", check=check["id"], detail=json.dumps(refusal.sentence))
            self.report(check["id"], "errored", refusal.sentence)
            shutil.rmtree(work, ignore_errors=True)
            return
        out = work / "out"
        out.mkdir(parents=True)
        env = {name: value for name, value in os.environ.items() if not name.startswith("SIGNER_ENV_")}
        env.update({f"SIGNER_ENV_{name}": value for name, value in check["job"]["env"].items() if ENV_NAME.fullmatch(name)})
        (work / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
        env.update(SIGNER_REPO=check["repo"], SIGNER_COMMIT=check["commit"], SIGNER_BRANCH=branch, SIGNER_CHECK=str(check["id"]))
        env.update(SIGNER_INPUTS=str(work / "inputs.json"))
        if self.relinquished(check["id"], work):
            return
        tool = run([*self.tools[operation], str(work / "inputs"), str(out)], env=env)
        self.logs.mkdir(parents=True, exist_ok=True)
        (self.logs / f"{check['id']}.log").write_bytes(tool.out + tool.err.encode())
        if self.relinquished(check["id"], work):
            return
        if tool.code != 0:
            self.report(check["id"], "failed", f"{operation} exited {tool.code}; what it said is in the signer's own log")
            shutil.rmtree(work, ignore_errors=True)
            return
        try:
            published = self.publish(check, operation, work, out / PUBLISH)
        except Refused as refusal:
            say("signer_unpublished", check=check["id"], detail=json.dumps(refusal.sentence))
            self.report(check["id"], "errored", refusal.sentence)
            shutil.rmtree(work, ignore_errors=True)
            return
        made = sorted(path for path in out.rglob("*") if path.is_file())
        record = {
            "account": self.account,
            "labels": self.labels,
            "signer_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
            "operation": operation,
            "repo": check["repo"],
            "commit": check["commit"],
            "branch": branch,
            "check": check["id"],
            "inputs": inputs,
            "published": published,
            "outputs": [{"path": path.relative_to(out).as_posix(), "sha256": hashlib.sha256(path.read_bytes()).hexdigest()} for path in made],
        }
        (out / "signed.json").write_text(json.dumps(record, indent=2) + "\n")
        made.append(out / "signed.json")
        put = self.steadily("put the signed outputs", lambda: self.network.put(made, OUTPUT))
        ids = [line.strip() for line in put.out.decode(errors="replace").splitlines()[: len(made)]] if put.code == 0 else []
        if len(ids) != len(made) or not all(blob.startswith("sha256:") for blob in ids):
            self.report(check["id"], "errored", f"the signed outputs were not put: {failed(put)}")
        else:
            files = [(path.relative_to(out).as_posix(), blob, path.stat().st_size) for path, blob in zip(made, ids)]
            self.report(check["id"], "passed", f"{operation} for {check['repo']} at {check['commit']} ({branch})", files)
        shutil.rmtree(work, ignore_errors=True)

    def publish(self, check, operation, work, asked):
        if not asked.exists():
            return {}
        try:
            wanted = json.loads(asked.read_text())
        except ValueError as error:
            raise Refused(f"the tool's {PUBLISH} does not parse: {error}") from None
        asked.unlink()
        bounds = self.publishing.get(check["repo"], {}).get(operation)
        if bounds is None:
            raise Refused(f"this signer publishes nothing for {operation} in {check['repo']}")
        if not isinstance(wanted, dict) or not set(wanted) <= {"files", "tag", "posts"}:
            raise Refused(f"the tool's {PUBLISH} is an object of files, tag and posts")
        placed = self.placed(check, operation, work, wanted.get("files", []), bounds.get("files"))
        tag = self.tagged(check, operation, wanted.get("tag"), bounds.get("tags"))
        posts = self.posting(check, operation, wanted.get("posts", []), bounds.get("rooms"))
        published = {}
        if placed:
            published["files"] = self.commit_files(check, placed)
        if tag is not None:
            published["tag"] = self.push_tag(check, *tag)
        if posts:
            published["posts"] = self.post_all(posts)
        return published

    def posting(self, check, operation, posts, rooms):
        if not isinstance(posts, list) or not all(isinstance(post, dict) for post in posts):
            raise Refused("the tool's posts are a list of {id, room, text}")
        if posts and rooms is None:
            raise Refused(f"this signer posts nowhere for {operation} in {check['repo']}")
        named = []
        for post in posts:
            message_id, room, text, under = post.get("id"), post.get("room"), post.get("text"), post.get("under")
            if not all(isinstance(value, str) and value.strip() for value in (message_id, room, text)):
                raise Refused("each of the tool's posts names its id, room and text as text")
            if room not in rooms:
                raise Refused(f"the tool asked to post in {room!r}, not one of {', '.join(rooms)}, where this signer posts for {operation}")
            if message_id in named:
                raise Refused(f"the tool asked for post {message_id!r} twice")
            if under is not None and under not in named:
                raise Refused(f"the tool asked to post {message_id!r} under {under!r}, no post before it")
            named.append(message_id)
        return posts

    def placed(self, check, operation, work, files, root):
        if not isinstance(files, list) or not all(isinstance(item, dict) for item in files):
            raise Refused(f"the tool's files are a list of {{path, from}}")
        if files and root is None:
            raise Refused(f"this signer publishes no files for {operation} in {check['repo']}")
        root = root if root is None or root.endswith("/") else f"{root}/"
        placed = []
        for item in files:
            path, given = item.get("path"), item.get("from")
            if not isinstance(path, str) or not isinstance(given, str):
                raise Refused("each of the tool's files names its path and from as text")
            if not path.startswith("/") or any(part in ("", ".", "..") for part in path[1:].split("/")):
                raise Refused(f"the tool asked to write {path!r}, which is not an absolute files path")
            if not path.startswith(root):
                raise Refused(f"the tool asked to write {path!r}, outside {root}, where this signer publishes {operation}'s files")
            source = (work / given).resolve()
            if work.resolve() not in source.parents or not source.is_file():
                raise Refused(f"the tool asked to write {given!r}, which is no file of this check's work")
            placed.append((path, source.read_bytes()))
        return placed

    def tagged(self, check, operation, tag, prefix):
        if tag is None:
            return None
        if prefix is None:
            raise Refused(f"this signer pushes no tags for {operation} in {check['repo']}")
        if not isinstance(tag, dict):
            raise Refused("the tool's tag is an object of name, message and time")
        name, message, time_s = tag.get("name"), tag.get("message"), tag.get("time")
        if not isinstance(name, str) or not isinstance(message, str) or type(time_s) is not int:
            raise Refused("the tool's tag names its name and message as text and its time as a whole unix time")
        ref = f"refs/tags/{name}"
        if not name.startswith(prefix):
            raise Refused(f"the tool asked for tag {name!r}, outside {prefix}, where this signer tags for {operation}")
        if not valid_ref_name(ref):
            raise Refused(f"the tool asked for tag {name!r}, which is no ref name forge takes")
        commit = check["commit"]
        body = tag_object(commit, name, f"signer {self.account} <{self.account}@duckpond>", time_s, message)
        oid = tag_oid(commit, body)
        held = self.tag_target(check["repo"], ref)
        if held is not None and held != oid:
            raise Refused(f"{check['repo']} already has {ref} at {held}, another record than this one ({oid})")
        return name, ref, oid, body, held == oid

    def commit_files(self, check, placed):
        pieces = [(path, data[start : start + CHUNK_SIZE]) for path, data in placed for start in range(0, len(data), CHUNK_SIZE)]
        chunks = {path: [] for path, _ in placed}
        with tempfile.TemporaryDirectory() as temp:
            names = [Path(temp) / f"chunk-{index}" for index in range(len(pieces))]
            for name, (_, piece) in zip(names, pieces):
                name.write_bytes(piece)
            put = self.steadily("put the files' chunks", lambda: self.network.put(names, CHUNK)) if names else Ran(0, b"", "")
        ids = [line.strip() for line in put.out.decode(errors="replace").splitlines()[: len(pieces)]] if put.code == 0 else []
        if len(ids) != len(pieces):
            raise Refused(f"the files' chunks were not put: {failed(put)}")
        for (path, _), blob in zip(pieces, ids):
            chunks[path].append(blob)
        message = f"signer: check {check['id']} of {check['repo']} at {check['commit'][:12]}"
        while True:
            head = self.asked(FILES, files_head(), "its head", 0)
            base = head.option(head.blob)
            submitted = self.network.submit(FILES, files_commit(base, message, [(path, len(data), chunks[path]) for path, data in placed]))
            if node_down(submitted):
                say("signer_unsteady", doing="commit the files", detail=json.dumps(failed(submitted)))
                self.pause(FOLLOW_PAUSE)
                continue
            outcome, reason, sentence = receipt(submitted)
            if outcome == "applied":
                self.taken([blob for blobs in chunks.values() for blob in blobs])
                return [{"path": path, "sha256": hashlib.sha256(data).hexdigest()} for path, data in placed]
            moved = reason == "stale" or (reason == "not_found" and "minted no snapshot" in sentence)
            if outcome == "rejected" and moved:
                continue
            raise Refused(f"files did not take the write: {reason or outcome}: {sentence}")

    def push_tag(self, check, name, ref, oid, body, done):
        if done:
            return {"name": name, "oid": oid}
        repo, commit = check["repo"], check["commit"]
        with tempfile.TemporaryDirectory() as temp:
            pack = Path(temp) / "tag.pack"
            pack.write_bytes(one_object_pack(commit, body))
            put = self.steadily("put the tag's pack", lambda: self.network.put([pack], PACK))
        blob = put.out.decode(errors="replace").strip().splitlines()[:1] if put.code == 0 else []
        if not blob:
            raise Refused(f"the tag's pack was not put: {failed(put)}")
        zero = "0" * len(commit)
        request = pkt_line(f"{zero} {oid} {ref}\0report-status") + b"0000"
        while True:
            pushed = self.network.submit(FORGE, forge_push(repo, request, blob[0]))
            if not node_down(pushed):
                break
            say("signer_unsteady", doing="push the tag", detail=json.dumps(failed(pushed)))
            self.pause(FOLLOW_PAUSE)
            if self.tag_target(repo, ref) == oid:
                return {"name": name, "oid": oid}
        outcome, reason, sentence = receipt(pushed)
        if outcome != "applied":
            raise Refused(f"forge did not take the tag: {reason or outcome}: {sentence}")
        if self.tag_target(repo, ref) != oid:
            raise Refused(f"forge took the push, but {ref} does not name {oid}")
        return {"name": name, "oid": oid}

    def tag_target(self, repo, ref):
        reader = self.asked(FORGE, forge_ref_names(repo, ref), "RefNames", 14)
        reader.u64()
        items, _ = reader.page(lambda: (reader.text(), reader.text()))
        return next((target for name, target in items if name == ref), None)

    def post_all(self, posts):
        seqs, published = {}, []
        for post in posts:
            seqs[post["id"]] = self.post(post, seqs.get(post.get("under")))
            published.append({"id": post["id"], "room": post["room"], "seq": seqs[post["id"]]})
        return published

    def post(self, post, under):
        held = self.message(post["id"])
        if held is not None:
            return held
        payload = conversations_post(post["room"], under, post["id"], post["text"])
        while True:
            submitted = self.network.submit(CONVERSATIONS, payload)
            if not node_down(submitted):
                break
            say("signer_unsteady", doing="post", detail=json.dumps(failed(submitted)))
            self.pause(FOLLOW_PAUSE)
            held = self.message(post["id"])
            if held is not None:
                return held
        outcome, reason, sentence = receipt(submitted)
        held = self.message(post["id"])
        if held is not None:
            return held
        if outcome != "applied":
            raise Refused(f"conversations did not take post {post['id']}: {reason or outcome}: {sentence}")
        raise Refused(f"conversations took post {post['id']}, but no message has its id")

    def message(self, message_id):
        ran = self.steadily("read a message", lambda: self.network.read(CONVERSATIONS, {"message_by_id": {"message_id": message_id}}))
        if ran.code != 0:
            raise Refused(f"{CONVERSATIONS} did not answer message_by_id: {failed(ran)}")
        try:
            row = json.loads(ran.out).get("message")
            return None if row is None else int(row["seq"])
        except (ValueError, AttributeError, KeyError, TypeError) as error:
            raise Refused(f"{CONVERSATIONS} answered message_by_id in another shape: {error!r}") from None


def main():
    home = Path(os.environ.get("SIGNER_HOME") or Path.home() / "Library/Application Support/ducktape-signer")
    try:
        config = json.loads((home / "config.json").read_text())
        config["labels"], config["builders"], config["repos"], config["tools"]
    except FileNotFoundError as error:
        say("signer_unconfigured", home=str(home), detail=json.dumps(repr(error)))
        return
    except (OSError, ValueError, KeyError, TypeError) as error:
        say("signer_unconfigured", home=str(home), detail=json.dumps(repr(error)))
        sys.exit(1)
    network = Network(shlex.split(os.environ.get("SIGNER_DUCKTAPE", "ducktape")), home / "keys")
    say("signer_serving", labels=",".join(config["labels"]), home=str(home))
    Signer(network, config, home).serve()


if __name__ == "__main__":
    main()
