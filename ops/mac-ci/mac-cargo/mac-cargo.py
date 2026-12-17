#!/usr/bin/env python3
# mac-cargo: forge's CI runner of account 130, in the gh-runner VM on mac-byeongsu. It claims the checks forge queues for
# it, runs each step with `sh -c` as the non-admin user builder in a worktree of the check's commit, puts the log in files
# at the check's folder and reports the check to forge. The runner's key stays in ~/mac-cargo, which builder cannot read.
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ACCOUNT = 130
NODE = "https://duckpond.ducktape.industries"
FORGE = "duck://duckpond-725bcad1/forge"
HOME = Path.home() / "mac-cargo"
CLI = [os.environ["DUCKTAPE_CLI"], "--workspace", str(HOME / "ws"), "--node", NODE]
LOGS = HOME / "logs"
BUILDER = "builder"
WORK = Path("/Users/builder")
STEP_PATH = "/opt/rust/1.96.1-aarch64-apple-darwin/bin:/opt/mac-cargo/bin:/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin"
POLL_SECONDS = 20
CHECK_STATE_EVERY = 60
LOW_DISK_BYTES = 8 << 30
CHUNK_BYTES = 1 << 20
LOG_TRIES = 24
LOG_PAUSE_SECONDS = 5
HOLD = HOME / "hold"
HOLD_SECONDS = 600
CHECK_STATES = ("queued", "running", "passed", "failed", "errored", "superseded", "waiting", "skipped")
FORGE_CLAIM, FORGE_REPORT = 40, 41
FORGE_CHECK, FORGE_QUEUED, FORGE_NEEDS = 42, 45, 46


def say(*words):
    print(time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), *words, file=sys.stderr, flush=True)


def signer_env():
    return {**os.environ, "DUCKTAPE_DEVICE_KEY_STORE": "file", "DUCKTAPE_PASSWORD": (HOME / "password").read_text().strip()}


def cli(*args):
    done = subprocess.run(CLI + list(args), env=signer_env(), capture_output=True, text=True, cwd="/")
    if done.returncode != 0:
        raise RuntimeError(f"ducktape {' '.join(args[:2])} exited {done.returncode}: {done.stderr.strip()[-400:]}")
    return done.stdout


def submit(program, op):
    return json.loads(cli("op", program, "--land", json.dumps(op)))


def u8(value):
    return bytes([value])


def u64(value):
    return value.to_bytes(8, "little")


def borsh_bytes(data):
    return len(data).to_bytes(4, "little") + data


def borsh_text(value):
    return borsh_bytes(value.encode())


def borsh_option(value, encode):
    return b"\x00" if value is None else b"\x01" + encode(value)


class Reader:
    def __init__(self, data):
        self.data = data
        self.at = 0

    def take(self, count):
        piece = self.data[self.at : self.at + count]
        if len(piece) != count:
            raise RuntimeError("forge's reply ended early")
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

    def principal(self):
        return self.u64() if self.u8() == 0 else None

    def check(self):
        row = {"id": self.u64(), "run": self.u64(), "repo": self.text(), "commit": self.text(), "workflow": self.text(), "attempt": self.u32()}
        job = {"id": self.text(), "runs_on": self.vec(self.text), "image": self.text(), "steps": self.vec(self.text)}
        job["env"] = self.vec(lambda: (self.text(), self.text()))
        self.vec(lambda: (self.text(), self.text())), self.vec(self.text), self.vec(self.u64)
        state = self.u8()
        row.update(job=job, state=CHECK_STATES[state] if state < len(CHECK_STATES) else f"state {state}")
        self.option(self.u64), self.option(self.principal), self.u64(), self.option(self.u64), self.option(self.u64), self.text(), self.option(self.text), self.option(self.text)
        return row

    def page(self, read):
        self.u64()
        return self.vec(read), self.option(self.bytes)


def forge_query(request):
    done = subprocess.run(CLI + ["query", "ducktape-industries/forge", "--raw"], input=request, env=signer_env(), capture_output=True, cwd="/")
    if done.returncode != 0:
        raise RuntimeError(f"ducktape query forge exited {done.returncode}: {done.stderr.decode(errors='replace').strip()[-400:]}")
    reader = Reader(done.stdout)
    reader.u8(), reader.u64()
    return reader


def forge_submit(op):
    with tempfile.TemporaryDirectory() as temp:
        file = Path(temp) / "op"
        file.write_bytes(op)
        done = subprocess.run(CLI + ["submit", "ducktape-industries/forge", str(file), "--preconfirm"], env=signer_env(), capture_output=True, text=True, cwd="/")
    said = done.stdout.strip()
    ran = done.returncode == 0
    if ran:
        if said.startswith("preconfirmed applied"):
            return True, said
        if said.startswith("preconfirmed rejected"):
            return False, said
    raise RuntimeError(f"ducktape submit forge exited {done.returncode}: {(done.stderr.strip() or said)[-400:]}")


def queued():
    items, after = [], None
    while True:
        reader = forge_query(u8(FORGE_QUEUED) + u64(ACCOUNT) + borsh_option(after, borsh_bytes) + borsh_option(None, u64))
        page, after = reader.page(reader.check)
        items += page
        if after is None:
            return items


def check_row(check):
    reader = forge_query(u8(FORGE_CHECK) + u64(check))
    return reader.option(reader.check)


def needed(check):
    reader = forge_query(u8(FORGE_NEEDS) + u64(check))
    return reader.vec(lambda: (reader.text(), reader.option(reader.u64)))


def check_dir(check):
    workflow = check["workflow"].removesuffix(".toml")
    return f"/shared/actions/{check['repo']}/{check['commit']}/{workflow}/{check['job']['id']}-{check['attempt']}"


def as_builder(env, cwd, script):
    pairs = [f"{name}={value}" for name, value in env.items()]
    return ["sudo", "-n", "-u", BUILDER, "/usr/bin/env", "-i", *pairs, "/bin/sh", "-c", 'cd "$1" && exec /bin/sh -c "$2"', "sh", str(cwd), script]


def stop_builder():
    subprocess.run(["sudo", "-n", "pkill", "-KILL", "-u", BUILDER], capture_output=True)


def base_env(repo):
    return {
        "HOME": str(WORK),
        "USER": BUILDER,
        "LOGNAME": BUILDER,
        "PATH": STEP_PATH,
        "LANG": "en_US.UTF-8",
        "TMPDIR": str(WORK / "tmp"),
        "DUCKTAPE_HOME": str(WORK / ".ducktape"),
        "CARGO_HOME": str(WORK / ".cargo"),
        "CARGO_TARGET_DIR": str(WORK / "target" / repo),
        "CARGO_NET_GIT_FETCH_WITH_CLI": "true",
    }


class Run:
    def __init__(self, check):
        self.check = check
        self.id = check["id"]
        self.folder = WORK / "checks" / f"check-{self.id}"
        self.src = self.folder / "src"
        self.mirror = WORK / "mirrors" / f"{check['repo']}.git"
        self.log = LOGS / f"check-{self.id}.log"
        self.ended = None

    def write(self, text):
        with open(self.log, "a") as sink:
            sink.write(text)

    def command(self, env, cwd, script):
        self.write(f"$ {script}\n")
        process = subprocess.Popen(as_builder(env, cwd, script), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, cwd="/")
        last = [""]

        def pump():
            with open(self.log, "ab") as sink:
                for line in process.stdout:
                    sink.write(line)
                    sink.flush()
                    last[0] = line.decode(errors="replace").strip() or last[0]

        reader = threading.Thread(target=pump, daemon=True)
        reader.start()
        while True:
            try:
                code = process.wait(timeout=CHECK_STATE_EVERY)
                break
            except subprocess.TimeoutExpired:
                self.ended = self.ended or self.stopped_from_outside()
                if self.ended:
                    stop_builder()
        reader.join(timeout=10)
        self.write(f"[exit {code}]\n")
        return code, last[0]

    def stopped_from_outside(self):
        try:
            row = check_row(self.id)
        except RuntimeError as error:
            say("unpolled", f"check={self.id}", json.dumps(str(error)[:300]))
            return None
        state = row["state"] if row else "gone"
        if state != "running":
            return ("dropped", f"the check is {state} now")
        return None

    def prepare(self):
        free = shutil.disk_usage("/").free
        if free < LOW_DISK_BYTES:
            self.write(f"# {free >> 30} GiB free: the cached target dirs are removed first\n")
            self.command(base_env(self.check["repo"]), WORK, f'rm -rf "{WORK}/target"')
        url = f"{FORGE}/{self.check['repo']}"
        commit = self.check["commit"]
        script = (
            f'mkdir -p "{WORK}/tmp" "{WORK}/.ducktape" "{self.folder}/out" "{self.folder}/needs" && '
            f'{{ [ -d "{self.mirror}" ] || git init -q --bare "{self.mirror}"; }} && '
            f'{{ git -C "{self.mirror}" fetch -q "{url}" {commit} || git -C "{self.mirror}" fetch -q "{url}" "+refs/heads/*:refs/heads/*"; }} && '
            f'git -C "{self.mirror}" worktree prune && '
            f'git -C "{self.mirror}" worktree add -q --detach "{self.src}" {commit}'
        )
        return self.command(base_env(self.check["repo"]), WORK, script)

    def steps(self):
        job = self.check["job"]
        if needed(self.id):
            return ("errored", "this runner does not fetch a needed job's outputs")
        code, last = self.prepare()
        if self.ended:
            return self.ended
        if code != 0:
            return ("errored", f"no worktree of {self.check['repo']} at {self.check['commit']}: {last}")
        env = {**base_env(self.check["repo"]), **dict(job["env"]), "OUT": str(self.folder / "out"), "NEEDS": str(self.folder / "needs")}
        for number, step in enumerate(job["steps"], 1):
            code, last = self.command(env, self.src, step)
            if self.ended:
                return self.ended
            if code != 0:
                return ("failed", f"step {number} ({step}) exited {code}: {last}"[:600])
        return ("passed", "every step passed")

    def cleanup(self):
        script = f'git -C "{self.mirror}" worktree remove --force "{self.src}" 2>/dev/null; rm -rf "{self.folder}"'
        subprocess.run(as_builder(base_env(self.check["repo"]), WORK, script), capture_output=True, cwd="/")

    def put_log(self):
        path = f"{check_dir(self.check)}/log"
        data = self.log.read_bytes()
        pieces = [data[start : start + CHUNK_BYTES] for start in range(0, len(data), CHUNK_BYTES)]
        ids = [hashlib.sha256(b"chunk " + str(len(piece)).encode() + b"\0" + piece).hexdigest() for piece in pieces]
        if pieces:
            folder = HOME / "chunks"
            shutil.rmtree(folder, ignore_errors=True)
            folder.mkdir()
            files = []
            for index, piece in enumerate(pieces):
                (folder / str(index)).write_bytes(piece)
                files.append(str(folder / str(index)))
            cli("blob", "put", "--kind", "chunk", *files)
            shutil.rmtree(folder, ignore_errors=True)
        change = {"Put": {"path": path, "exec": False, "meta": [], "content": {"Chunks": {"size": len(data), "chunks": [{"Sha256": id} for id in ids]}}}}
        refusal = ""
        for attempt in range(LOG_TRIES):
            try:
                receipt = submit("ducktape-industries/files", {"Commit": {"base": None, "message": f"mac-cargo: check {self.id}'s log", "changes": [change]}})
                if receipt.get("ok") is True:
                    return path, None
                refusal = json.dumps(receipt)[:300]
            except RuntimeError as error:
                refusal = str(error)[:300]
            say("log_unwritten", f"check={self.id}", f"attempt={attempt}", json.dumps(refusal))
            chunk_not_held_yet = "is not on the network" in refusal
            refused_for_good = " rejected " in refusal and not chunk_not_held_yet
            if refused_for_good:
                break
            time.sleep(LOG_PAUSE_SECONDS)
        return None, f"its log was not written: {refusal[:200]}"

    def go(self):
        LOGS.mkdir(exist_ok=True)
        self.write(f"# mac-cargo (account {ACCOUNT}) check {self.id}: {self.check['repo']} {self.check['commit']} {self.check['workflow']} {self.check['job']['id']}\n")
        try:
            state, summary = self.steps()
        except Exception as error:
            state, summary = "errored", f"the runner failed: {error!r}"[:600]
        self.cleanup()
        self.write(f"# {state}: {summary}\n")
        say("ran", f"check={self.id}", state, json.dumps(summary)[:300])
        if state == "dropped":
            return
        try:
            log, note = self.put_log()
        except Exception as error:
            log, note = None, f"its log was not written: {error!r}"[:300]
        if note:
            summary = f"{summary}; {note}"
        report(self.id, state, summary, log)


def report(check, state, summary, log):
    op = u8(FORGE_REPORT) + u64(check) + u8(CHECK_STATES.index(state)) + borsh_text(summary) + borsh_option(log, borsh_text)
    for attempt in range(LOG_TRIES):
        try:
            applied, said = forge_submit(op)
        except RuntimeError as error:
            say("unreported", f"check={check}", f"attempt={attempt}", json.dumps(str(error)[:300]))
            time.sleep(LOG_PAUSE_SECONDS)
            continue
        say("reported" if applied else "unreported", f"check={check}", state, json.dumps(said)[:300])
        return


def held():
    try:
        return time.time() - HOLD.stat().st_mtime < HOLD_SECONDS
    except FileNotFoundError:
        return False


def main():
    say("started", f"account={ACCOUNT}")
    while True:
        if held():
            time.sleep(POLL_SECONDS)
            continue
        try:
            for check in sorted(queued(), key=lambda check: check["id"]):
                applied, said = forge_submit(u8(FORGE_CLAIM) + u64(check["id"]))
                if applied:
                    say("claimed", f"check={check['id']}", check["repo"], check["commit"], check["job"]["id"])
                    Run(check).go()
                    break
                say("unclaimed", f"check={check['id']}", json.dumps(said)[:300])
        except Exception as error:
            say("loop", repr(error)[:600])
        time.sleep(POLL_SECONDS)


if __name__ == "__main__":
    main()
