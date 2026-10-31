#!/usr/bin/env python3
# watch: duckpond's alarms, off the chain and read-only. Each sample reads the node's and the public /v1/status, ccs, harness's model budget, the Kubernetes API, the Deployments duckpond runs on, the run container of the warm pod /shared/tools/warm-pod names, and judges each alert rule (a metric, its line and its channel: block rate, disks, each conversation's cache hit rate, booked wakes overdue) that WATCH_RULES and the files document WATCH_RULES_FILE declare; once a UTC day it reads what each app release channel WATCH_CHANGELOG names has published.
# It posts to chat channel `alerts`, or a rule's own channel, when a check turns bad and when it is good again, and a conversation's cache hit rate under its line once a UTC day and again each 10 points lower, never waiting on a block, and hands an alert that no block carries by the next sample to the pager command `WATCH_PAGER` names; a channel that published posts one entry of the release notes merged since its last one to the changelog's channel.
# ops/k8s/watch/watch.yaml runs it on fabrics-1, watch-test.py tests it, and `watch.py once` prints one sample.
import json
import os
import re
import shlex
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, replace
from pathlib import Path

SAMPLE_S = 10
RATE_WINDOW_S = 40
ATTEMPTS_PER_LINE = 10
ALLOWED = "allowed"
GB = 10**9
METRICS = ("block_rate", "disk_free_bytes", "disk_free_percent", "disk_used_percent", "conversation_hit_rate", "overdue_wakes")
DISK_METRICS = ("disk_free_bytes", "disk_free_percent", "disk_used_percent")
HIT_RATE = "conversation_hit_rate"
OVERDUE = "overdue_wakes"
WAKE = "ducktape-industries/wake"
HOUR_MS = 3_600_000
DAY_MS = 24 * HOUR_MS
WORSE_BY = 10
SERVICE_ACCOUNT = Path("/var/run/secrets/kubernetes.io/serviceaccount")
LEVELS = {"alert_unposted": "warn", "check_unread": "warn", "page_failed": "warn"}
OK, BAD, UNREAD = "ok", "bad", "unread"
MARKS = {BAD: "🔴", OK: "🟢"}
TURN_AFTER = 2
SHAPE_ERRORS = (AttributeError, KeyError, TypeError, ValueError)
WARM_POD_RUN = "run"
NOTE = "Release note:"
JOB_MARK = re.compile(r"\s*\([Jj]-\d+[^()]*\)")


class Unread(Exception):
    pass


def say(event, **fields):
    print(json.dumps({"level": LEVELS.get(event, "info"), "event": event, **fields}, sort_keys=True), flush=True)


def worth_a_line(attempts):
    return attempts == 1 or attempts % ATTEMPTS_PER_LINE == 0


@dataclass(frozen=True)
class Reading:
    check: str
    label: str
    seen: str
    value: str
    after: int = 1
    channel: str = ""


def judged(check, label, bad, value, after=1):
    return Reading(check, label, BAD if bad else OK, value, after)


def unread(check, label, why):
    return Reading(check, label, UNREAD, why)


class Http:
    def __init__(self, opener=urllib.request.urlopen):
        self.opener = opener

    def get(self, url, headers=None, context=None):
        code, _, body = self.answer(url, headers, context)
        return code, body

    def answer(self, url, headers=None, context=None):
        request = urllib.request.Request(url, headers={"User-Agent": "watch", **(headers or {})})
        try:
            with self.opener(request, timeout=SAMPLE_S, context=context) as answer:
                return answer.status, lowered(answer.headers), answer.read()
        except urllib.error.HTTPError as error:
            return error.code, lowered(error.headers), error.read()
        except OSError as error:
            raise Unread(str(error)) from error


def lowered(headers):
    return {name.lower(): value for name, value in (headers or {}).items()}


def height_of(status):
    size = int.from_bytes(status[:4], "little")
    at = 4 + size + 24
    if len(status) < at + 8:
        raise Unread(f"/v1/status answered {len(status)} bytes, too few to hold a height")
    return int.from_bytes(status[at : at + 8], "little")


def status_reading(check, label, http, url):
    try:
        code, body = http.get(url + "/v1/status")
        if code != 200:
            return judged(check, label, True, f"answered {code}"), None
        height = height_of(body)
    except Unread as error:
        return judged(check, label, True, f"no answer: {error}"), None
    return judged(check, label, False, f"height {height}"), height


def block_rate(samples, now_ms, height):
    if height is None:
        return [], "the node did not answer"
    samples = [*samples, (now_ms, height)]
    old = [sample for sample in samples if now_ms - sample[0] >= RATE_WINDOW_S * 1000]
    if not old:
        return samples, f"measuring its first {RATE_WINDOW_S} s"
    since, base = old[-1]
    kept = samples[samples.index(old[-1]) :]
    seconds = (now_ms - since) / 1000
    return kept, ((height - base) / seconds, seconds)


def rate_judged(rule, measured, posted=None):
    if isinstance(measured, str):
        return unread(rule_check(rule), rule.label, measured)
    rate, seconds = measured
    value = f"{rate:.2f} blocks/s over the last {seconds:.0f} s, {rule_text(rule)}"
    return rule_reading(rule, rule_check(rule), rule.label, is_bad(rule, rate, posted), value)


def rate_reading(samples, now_ms, height, rule, posted=None):
    kept, measured = block_rate(samples, now_ms, height)
    return kept, rate_judged(rule, measured, posted)


def public_reading(http, url, direct):
    label = "public /v1/status"
    if direct.seen != OK:
        return unread("public", label, "the node itself did not answer")
    reading, _ = status_reading("public", label, http, url)
    return replace(reading, after=TURN_AFTER)


def ccs_reading(http, base):
    label = "ccs"
    try:
        code, _ = http.get(base + "/ccs/status")
    except Unread as error:
        return judged("ccs", label, True, f"no answer: {error}")
    return judged("ccs", label, code >= 500, f"/ccs/status answered {code}")


def limited(status):
    return status is not None and status != ALLOWED


def budget_reading(report):
    label = "model budget"
    found = []
    for account in report["accounts"]:
        name = account.get("label") or account["account"]
        if limited(account.get("status")):
            found.append(f"{name} is {account['status']}")
        for window in account["windows"]:
            if limited(window.get("status")):
                found.append(f"{name}'s {window['name']} window is {window['status']} at {window['utilization']}")
    if found:
        return judged("budget", label, True, "; ".join(found))
    return judged("budget", label, False, f"every window of {len(report['accounts'])} accounts is {ALLOWED}")


@dataclass(frozen=True)
class Rule:
    name: str
    label: str
    metric: str
    line: float
    bad_at_or_over: bool
    clear: float | None = None
    after: int = TURN_AFTER
    path: str = ""
    floor: float = 0
    channel: str = ""
    blocks: int = 0

    @staticmethod
    def of(row):
        name, metric = row["name"], row.get("metric")
        if "/" in name:
            raise ValueError(f"rule {name}'s name holds a /, which watch keeps for the agent and conversation a check names")
        if metric not in METRICS:
            raise ValueError(f"rule {name}'s metric is one of {', '.join(METRICS)}, not {metric}")
        sides = [side for side in ("under", "at") if side in row]
        if len(sides) != 1:
            raise ValueError(f"rule {name} names one line, under or at, not {' and '.join(sides) or 'none'}")
        bad_at_or_over = sides[0] == "at"
        hit_rate_at_a_line = metric == HIT_RATE and bad_at_or_over
        if hit_rate_at_a_line:
            raise ValueError(f"rule {name} judges a hit rate under a line, not at one")
        reads_a_disk_it_does_not_name = metric in DISK_METRICS and not row.get("path")
        if reads_a_disk_it_does_not_name:
            raise ValueError(f"rule {name}'s metric {metric} reads the disk at path, which it does not name")
        floor = row.get("floor")
        floor_without_hit_rate = floor is not None and metric != HIT_RATE
        if floor_without_hit_rate:
            raise ValueError(f"rule {name} sets a floor of uncached tokens, which only {HIT_RATE} has")
        hit_rate_that_turns = metric == HIT_RATE and (row.get("clear") is not None or "after" in row)
        if hit_rate_that_turns:
            raise ValueError(f"rule {name} posts a conversation's hit rate once a UTC day and never good again, so it names no clear and no after")
        blocks = row.get("blocks")
        blocks_without_overdue = blocks is not None and metric != OVERDUE
        if blocks_without_overdue:
            raise ValueError(f"rule {name} counts wakes some blocks past their block, which only {OVERDUE} reads")
        if int(blocks or 0) < 0:
            raise ValueError(f"rule {name} counts wakes 0 blocks or more past their block, not {blocks}")
        after = int(row.get("after", TURN_AFTER))
        if after < 1:
            raise ValueError(f"rule {name} turns after one sample or more, not {after}")
        clear = None if row.get("clear") is None else float(row["clear"])
        rule = Rule(name, row["label"], metric, float(row[sides[0]]), bad_at_or_over, clear, after, row.get("path", ""), float(floor or 0), row.get("channel", ""), int(blocks or 0))
        on_the_bad_side = clear is not None and not past_on_the_good_side(rule, clear)
        if on_the_bad_side:
            raise ValueError(f"rule {name}'s clear line {clear:g} is not past its line {rule.line:g} on the good side")
        return rule


def deployed_rules(rows):
    rules = tuple(Rule.of(row) for row in rows)
    twice = names_twice(rules)
    if twice:
        raise ValueError(f"rules named twice: {', '.join(twice)}")
    return rules


def names_twice(rules):
    names = [rule.name for rule in rules]
    return sorted({name for name in names if names.count(name) > 1})


def past_on_the_good_side(rule, clear):
    return clear < rule.line if rule.bad_at_or_over else clear > rule.line


def is_bad(rule, value, posted=None):
    banded = posted == BAD and rule.clear is not None
    line = rule.clear if banded else rule.line
    return value >= line if rule.bad_at_or_over else value < line


def rule_check(rule):
    return f"rule-{rule.name}"


def rule_reading(rule, check, label, bad, value):
    return Reading(check, label, BAD if bad else OK, value, rule.after, rule.channel)


def amount(metric, line):
    match metric:
        case "disk_free_bytes":
            return f"{line / GB:g} GB free"
        case "disk_free_percent":
            return f"{line:g}% free"
        case "disk_used_percent":
            return f"{line:g}% used"
        case "block_rate":
            return f"{line:g} blocks/s"
        case "conversation_hit_rate":
            return f"{line:g}% hit rate"
        case "overdue_wakes":
            return f"{line:g} wake" if line == 1 else f"{line:g} wakes"


def rule_text(rule):
    bad, good = ("bad at", "good again under") if rule.bad_at_or_over else ("bad under", "good again at")
    text = f"{bad} {amount(rule.metric, rule.line)}"
    if rule.floor:
        text = f"{text} once {rule.floor:,.0f} tokens are uncached"
    if rule.metric == OVERDUE:
        text = f"{text} more than {rule.blocks} blocks past its block"
    return text if rule.clear is None else f"{text}, {good} {amount(rule.metric, rule.clear)}"


def disk_value(metric, stat):
    match metric:
        case "disk_free_bytes":
            return stat.f_bavail * stat.f_frsize
        case "disk_free_percent":
            return stat.f_bavail * 100 / stat.f_blocks
        case "disk_used_percent":
            return 100 - stat.f_bavail * 100 // stat.f_blocks


def disk_reading(rule, stat, posted=None):
    free = stat.f_bavail * stat.f_frsize
    capacity = stat.f_blocks * stat.f_frsize
    shown = f"{free / GB:.1f} GB free of {capacity / GB:.1f} GB ({stat.f_bavail * 100 // stat.f_blocks}% free), {rule_text(rule)}"
    return rule_reading(rule, rule_check(rule), rule.label, is_bad(rule, disk_value(rule.metric, stat), posted), shown)


def disk_read(rule, stat=os.statvfs, posted=None):
    try:
        return disk_reading(rule, stat(rule.path), posted)
    except OSError as error:
        return unread(rule_check(rule), rule.label, f"{rule.path} does not read: {error}")


class Kube:
    def __init__(self, http, mount=SERVICE_ACCOUNT, environ=os.environ):
        self.http = http
        self.mount = mount
        self.environ = environ

    def get(self, path):
        token = (self.mount / "token").read_text().strip()
        context = ssl.create_default_context(cafile=str(self.mount / "ca.crt"))
        host = self.environ["KUBERNETES_SERVICE_HOST"]
        bracketed = f"[{host}]" if ":" in host else host
        url = f"https://{bracketed}:{self.environ['KUBERNETES_SERVICE_PORT']}{path}"
        return self.http.get(url, {"Authorization": f"Bearer {token}", "Accept": "application/json"}, context)


def api_reading(kube):
    label = "Kubernetes API"
    try:
        code, body = kube.get("/readyz")
    except Unread as error:
        return judged("kube", label, True, f"no answer: {error}")
    return judged("kube", label, code != 200, f"/readyz answered {code} {body.decode(errors='replace').strip()}")


def available(deployment):
    conditions = deployment.get("status", {}).get("conditions", [])
    held = [condition for condition in conditions if condition["type"] == "Available"]
    return held[0] if held else {"status": "Unknown", "reason": "NoAvailableCondition", "message": ""}


def deployment_reading(kube, api, name):
    check = f"deployment-{name.replace('/', '-')}"
    label = f"Deployment {name}"
    if api.seen != OK:
        return unread(check, label, "the Kubernetes API is not ready")
    namespace, deployment = name.split("/")
    try:
        code, body = kube.get(f"/apis/apps/v1/namespaces/{namespace}/deployments/{deployment}")
    except Unread as error:
        return unread(check, label, f"no answer: {error}")
    if code != 200:
        return judged(check, label, True, f"the API answered {code}")
    condition = available(json.loads(body))
    value = f"Available {condition['status']} ({condition.get('reason', '')}) {condition.get('message', '')}".strip()
    return judged(check, label, condition["status"] != "True", value)


def file_held(cli, path):
    stat = cli.query("files", {"stat": {"at": None, "path": path}})["stat"]
    file = (stat["entry"] or {"node": {}})["node"].get("file")
    if file is None:
        return None, ""
    if file["size"] == 0:
        return file["file"], ""
    read = {"read": {"at": stat["snapshot"], "len": file["size"], "offset": 0, "path": path}}
    return file["file"], bytes.fromhex(cli.query("files", read)["contents"]["bytes"]).decode(errors="replace")


def warm_pod_named(cli, path):
    return file_held(cli, path)[1].strip()


def run_container_reading(check, label, name, pod):
    statuses = pod.get("status", {}).get("containerStatuses") or []
    runs = [status for status in statuses if status["name"] == WARM_POD_RUN]
    if not runs:
        return unread(check, label, f"{name} reports no state for its {WARM_POD_RUN} container")
    state = runs[0].get("state") or {}
    ended = state.get("terminated")
    if ended is not None:
        return judged(check, label, True, f"{name}'s {WARM_POD_RUN} container ended: {ended.get('reason', 'no reason given')}, exit {ended.get('exitCode')}")
    return judged(check, label, False, f"{name}'s {WARM_POD_RUN} container is {next(iter(state), 'in no state')}")


def warm_pod_answer_reading(check, label, path, namespace, name, code, body):
    match code:
        case 200:
            return run_container_reading(check, label, name, json.loads(body))
        case 404:
            return judged(check, label, True, f"{path} names {name}, which namespace {namespace} does not hold (404)")
        case _:
            return unread(check, label, f"the API answered {code} for pod {namespace}/{name}")


def warm_pod_reading(cli, kube, api, path, namespace):
    return replace(warm_pod_seen(cli, kube, api, path, namespace), after=TURN_AFTER)


def warm_pod_seen(cli, kube, api, path, namespace):
    check, label = "warm-pod", "warm pod"
    if api.seen != OK:
        return unread(check, label, "the Kubernetes API is not ready")
    try:
        name = warm_pod_named(cli, path)
    except Unread as error:
        return unread(check, label, f"files did not answer: {error}")
    except SHAPE_ERRORS as error:
        return unread(check, label, f"files answered {path} in another shape: {error!r}")
    if not name:
        return judged(check, label, True, f"{path} names no pod")
    try:
        code, body = kube.get(f"/api/v1/namespaces/{namespace}/pods/{urllib.parse.quote(name, safe='')}")
        return warm_pod_answer_reading(check, label, path, namespace, name, code, body)
    except Unread as error:
        return unread(check, label, f"no answer for pod {namespace}/{name}: {error}")
    except SHAPE_ERRORS as error:
        return unread(check, label, f"the API answered pod {namespace}/{name} in another shape: {error!r}")


@dataclass(frozen=True)
class Channel:
    check: str
    label: str
    tags: str
    emoji: str
    branch: str
    manifest: str = ""
    prefix: str = ""
    since: str = ""
    since_sequence: int = 0

    @staticmethod
    def of(row):
        fields = (row.get(name, "") for name in ("manifest", "prefix", "since"))
        channel = Channel(row["check"], row["label"], row["tags"], row["emoji"], row["branch"], *fields, int(row.get("since_sequence", 0)))
        names_one = bool(channel.manifest) != bool(channel.prefix)
        if not names_one:
            raise ValueError(f"changelog channel {channel.check} names one of manifest and prefix")
        return channel

    def seeded(self):
        return {"sequence": self.since_sequence, "commit": self.since, "read": ""} if self.since else None


@dataclass(frozen=True)
class Changelog:
    channel: str
    repo: str
    channels: tuple

    @staticmethod
    def of(row):
        return Changelog(row["channel"], row["repo"], tuple(Channel.of(each) for each in row["channels"]))


@dataclass(frozen=True)
class Published:
    sequence: int
    commit: str
    version: str
    at: str


def answered(http, url):
    code, body = http.get(url)
    if code != 200:
        raise Unread(f"{url} answered {code}")
    return body


def manifest_published(http, url):
    manifest = json.loads(json.loads(answered(http, url))["manifest"])
    display = manifest["release"]["display"]
    commit = display.rpartition("+")[2]
    named = bool(commit) and not commit.strip("0123456789abcdef")
    if not named:
        raise Unread(f"{url} names no commit in {display!r}")
    return Published(int(manifest["sequence"]), commit, display, manifest["published_at"])


def tags_published(cli, repo, channel):
    marked = f"refs/tags/{channel.prefix}"
    builds, after = [], None
    while True:
        page = cli.query("forge", {"ref_names": {"repo": repo, "prefix": marked, "page": {"after": after, "limit": None}}})["ref_names"]["page"]
        builds.extend(int(row["name"][len(marked) :]) for row in page["items"] if row["name"][len(marked) :].isdigit())
        after = page["next"]
        if after is None:
            break
    if not builds:
        raise Unread(f"{repo} holds no {marked}<build>")
    build = max(builds)
    tagged = {"log": {"repo": repo, "from": {"ref": f"{marked}{build}".encode().hex()}, "exclude": None, "page": {"after": None, "limit": 1}}}
    [commit] = cli.query("forge", tagged)["log"]["page"]["items"][:1]
    return Published(build, commit["oid"], f"build {build}", "")


def published_by(http, cli, repo, channel):
    return manifest_published(http, channel.manifest) if channel.manifest else tags_published(cli, repo, channel)


def log_query(repo, branch, since, after):
    exclude = None if since is None else {"oid": since}
    return {"log": {"repo": repo, "from": {"ref": f"refs/heads/{branch}".encode().hex()}, "exclude": exclude, "page": {"after": after, "limit": None}}}


def commits_to(cli, repo, branch, commit, since):
    rows, tip, after = {}, None, None
    while True:
        page = cli.query("forge", log_query(repo, branch, since, after))["log"]["page"]
        for row in page["items"]:
            rows[row["oid"]] = row
            if tip is None and row["oid"].startswith(commit):
                tip = row["oid"]
        after = page["next"]
        settled = after is None or (since is None and tip is not None)
        if settled:
            break
    if tip is None:
        raise Unread(f"{repo}'s {branch} holds no {commit} past {since}")
    found, at = [], tip
    while at in rows:
        row = rows[at]
        message = bytes.fromhex(row["message"]).decode(errors="replace")
        noted = any(line.startswith(NOTE) for line in message.splitlines())
        found.append((at, message, len(row["parents"]) > 1 and not noted))
        if since is None:
            break
        at = row["parents"][0] if row["parents"] else None
    return found


def change_of(subject):
    head, mark, tail = subject.rpartition(" (change ")
    number = tail.removesuffix(")")
    numbered = bool(mark) and tail.endswith(")") and number.isdigit()
    return (head, number) if numbered else (subject, None)


def note_of(message):
    subject, *body = message.splitlines() or [""]
    title, number = change_of(subject)
    said = next((line[len(NOTE) :].strip() for line in body if line.startswith(NOTE)), "") or title
    said = JOB_MARK.sub("", said).strip()
    return number, None if said.rstrip(".").lower() == "none" else said


def digest(changelog, channel, published, commits, since):
    notes = [(oid, *note_of(message)) for oid, message, merge in commits if not merge]
    said = [note for _, _, note in notes if note is not None]
    if not said:
        return []
    root = f"release-{channel.check}-{commits[0][0][:12]}"
    seen = f"published {published.at}" if published.at else f"uploaded as {published.version}"
    text = [f"{channel.tags} {channel.emoji} **{channel.label} {published.version}: what's new**", *(f"• {note}" for note in said), f"*{seen} · rollback: the previous build · posted by watch*"]
    named = ", ".join(number or oid[:8] for oid, number, note in notes if note is not None)
    quiet = ", ".join(number or oid[:8] for oid, number, note in notes if note is None)
    details = [
        "**Deploy details**",
        f"• Channel: {channel.label}, {published.version}, sequence {published.sequence}",
        f"• Source: {changelog.repo} {channel.branch} `{commits[0][0]}`",
        f"• Since: `{since}`",
        f"• Changes: {named}",
        *([f"• Left out, release note none: {quiet}"] if quiet else []),
    ]
    item = {"channel": changelog.channel, "markdown": True, "paged": True, "tried": 0}
    return [{**item, "id": root, "text": "\n".join(text)}, {**item, "id": f"{root}-details", "under": root, "text": "\n".join(details)}]


def channel_read(http, cli, repo, channel, held):
    published = published_by(http, cli, repo, channel)
    same = held is not None and held["commit"].startswith(published.commit)
    moved = held is None or (published.sequence > held["sequence"] and not same)
    since = None if held is None else held["commit"]
    return published, commits_to(cli, repo, channel.branch, published.commit, since) if moved else []


def changelog_failed(failing, channel, why):
    if channel.check not in failing:
        say("changelog_unread", channel=channel.check, detail=why)
    return failing | {channel.check}


def changelog_step(state, changelog, http, cli, now_ms):
    day = time.strftime("%Y-%m-%d", time.gmtime(now_ms / 1000))
    kept = dict(state["changelog"])
    failing = set(state["changelog_unread"])
    posts = list(state["posts"])
    for channel in changelog.channels:
        held = kept.get(channel.check) or channel.seeded()
        if held is not None and held["read"] == day:
            continue
        try:
            published, commits = channel_read(http, cli, changelog.repo, channel, held)
        except Unread as error:
            failing = changelog_failed(failing, channel, str(error))
            continue
        except SHAPE_ERRORS as error:
            failing = changelog_failed(failing, channel, f"answered in another shape: {error!r}")
            continue
        failing.discard(channel.check)
        entry = digest(changelog, channel, published, commits, held["commit"]) if held is not None and commits else []
        posts.extend(entry)
        top = commits[0][0] if commits else held["commit"]
        kept[channel.check] = {"sequence": published.sequence, "commit": top, "read": day}
        say("changelog_read", channel=channel.check, sequence=published.sequence, commit=top, posts=len(entry))
    return {**state, "changelog": kept, "changelog_unread": sorted(failing), "posts": posts}


class Cli:
    def __init__(self, ducktape, node, workspace, keys, runner=subprocess.run):
        self.ducktape = ducktape
        self.node = node
        self.workspace = workspace
        self.keys = keys
        self.runner = runner

    def env(self):
        return dict(
            os.environ,
            NO_COLOR="1",
            DUCKTAPE_DEVICE_KEY_STORE="file",
            DUCKTAPE_USER_KEY=str(self.keys / "key"),
            DUCKTAPE_PASSWORD=(self.keys / "password").read_text().strip(),
        )

    def call(self, *args):
        argv = [*self.ducktape, "--workspace", str(self.workspace), "--node", self.node, *args]
        try:
            done = self.runner(argv, capture_output=True, env=self.env(), timeout=SAMPLE_S)
        except subprocess.TimeoutExpired as expired:
            raise Unread(f"ducktape {args[0]} did not answer within {SAMPLE_S} s") from expired
        if done.returncode != 0:
            raise Unread(done.stderr.decode(errors="replace").strip() or f"ducktape exited {done.returncode}")
        return json.loads(done.stdout)

    def query(self, program, query, confirmed=False):
        return self.call("query", program, json.dumps(query), *(["--confirmed"] if confirmed else []))

    def op(self, program, op):
        return self.call("op", program, json.dumps(op))


def budget_read(cli):
    try:
        report = cli.query("harness", "budget_facts")["budget_facts"]["budget"]
    except Unread as error:
        return unread("budget", "model budget", f"harness did not answer: {error}")
    return budget_reading(report)


def meter_rows(cli, hour):
    rows, after = [], None
    while True:
        page = cli.query("harness", {"meter": {"hour": hour, "agent": None, "page": {"after": after, "limit": None}}})["meter"]
        rows.extend(page["items"])
        after = page["next"]
        if after is None:
            return rows


def conversation_usage(rows):
    return {(row["agent"], row["conversation"]): (row["usage"]["cache_read"], row["usage"]["cache_write"] + row["usage"]["input"]) for row in rows}


def entity_check(rule, key):
    return "/".join([rule_check(rule), *map(str, key)])


def bad_hit_rate(rule, read, uncached):
    measured = read + uncached > 0 and uncached >= rule.floor
    rate = 100 * read / (read + uncached) if measured else None
    return rate if rate is not None and rate < rule.line else None


def hit_rate_text(rule, read, uncached):
    rate = 100 * read / (read + uncached)
    return f"{rate:.1f}% hit rate this UTC hour, {read:,} tokens read from cache and {uncached:,} not (cache_write and input); {rule_text(rule)}"


def hit_rate_step(state, judged, names, now_ms):
    day = now_ms // DAY_MS
    alerted = {check: row for check, row in state["alerted"].items() if row["day"] == day}
    outbox = list(state["outbox"])
    for rule, usage in judged:
        for key, (read, uncached) in sorted(usage.items()):
            rate = bad_hit_rate(rule, read, uncached)
            check = entity_check(rule, key)
            before = alerted.get(check)
            quiet = rate is None or (before is not None and rate > before["rate"] - WORSE_BY)
            if quiet:
                continue
            alerted[check] = {"day": day, "rate": rate}
            reading = rule_reading(rule, check, names.label(rule, key), True, hit_rate_text(rule, read, uncached))
            say("alerted", check=check, value=reading.value)
            outbox.append(alert_item(reading, now_ms))
    return {**state, "alerted": alerted, "outbox": outbox}


def overdue_rows(cli, blocks):
    rows, after = [], None
    while True:
        page = cli.query(WAKE, {"overdue": {"blocks": blocks, "page": {"after": after, "limit": None}}})["overdue"]
        rows.extend(page["items"])
        after = page["next"]
        if after is None:
            return rows, page["height"]


def overdue_text(rule, rows, height, names):
    if not rows:
        return f"no booked wake is more than {rule.blocks} blocks past its block at block {height}; {rule_text(rule)}"
    oldest = min(rows, key=lambda row: (row["event"]["height"]["height"], row["id"]))
    due = oldest["event"]["height"]["height"]
    count = "1 booked wake is" if len(rows) == 1 else f"{len(rows)} booked wakes are"
    return f"{count} more than {rule.blocks} blocks past their block at block {height}; the oldest, wake {oldest['id']} of {names.agent(oldest['account'])}, was due at block {due}, {height - due} blocks ago; {rule_text(rule)}"


def overdue_read(rule, cli, names, posted=None):
    try:
        rows, height = overdue_rows(cli, rule.blocks)
        text = overdue_text(rule, rows, height, names)
    except Unread as error:
        return unread(rule_check(rule), rule.label, f"wake did not answer: {error}")
    return rule_reading(rule, rule_check(rule), rule.label, is_bad(rule, len(rows), posted), text)


class Names:
    def __init__(self, cli):
        self.cli = cli
        self.agents = {}
        self.places = {}

    def agent(self, number):
        if number not in self.agents:
            profile = self.cli.query("identity", {"profile": {"number": number}})["profile"]
            self.agents[number] = f"account {number}" if profile is None else f"{profile['name']} ({number})"
        return self.agents[number]

    def place(self, conversation):
        if conversation not in self.places:
            thread = self.cli.query("harness", {"thread": {"thread": conversation}})["thread"]
            self.places[conversation] = "" if thread is None else thread["place"]
        return self.places[conversation]

    def label(self, rule, key):
        try:
            agent = self.agent(key[0])
            place = self.place(key[1])
        except Unread:
            agent, place = f"account {key[0]}", ""
        where = f" in {place}" if place else ""
        return f"{rule.label}: {agent}, conversation {key[1]}{where}"


def rules_file_parsed(file, text, deployed, held):
    try:
        rows = json.loads(text) if text.strip() else []
        if not isinstance(rows, list):
            raise ValueError("it holds no JSON list of rules")
        twice = names_twice([*deployed, *(Rule.of(row) for row in rows)])
        if twice:
            raise ValueError(f"rules named twice: {', '.join(twice)}")
    except SHAPE_ERRORS as error:
        deployed_names = {rule.name for rule in deployed}
        kept = [row for row in held["rows"] if row["name"] not in deployed_names]
        return {"file": file, "rows": kept, "error": f"{error.__class__.__name__}: {error}"}
    return {"file": file, "rows": rows, "error": ""}


def rules_file_step(cli, path, deployed, held):
    label = f"alert rules {path}"
    try:
        file, text = file_held(cli, path)
    except Unread as error:
        return held, unread("rules", label, f"files did not answer: {error}")
    deployed_names = sorted(rule.name for rule in deployed)
    read_against_other_rules = held["file"] != file or held.get("deployed") != deployed_names
    if read_against_other_rules:
        held = {**rules_file_parsed(file, text, deployed, held), "deployed": deployed_names}
    count = len(held["rows"])
    if held["error"]:
        return held, judged("rules", label, True, f"{held['error']}; holding the {count} rules it held before")
    return held, judged("rules", label, False, f"{count} rules")


@dataclass(frozen=True)
class Config:
    node: str
    public: str
    ccs: str
    channel: str
    rules: tuple
    deployments: tuple
    warm_pod_file: str = ""
    warm_pod_namespace: str = ""
    changelog: object = None
    rules_file: str = ""

    @staticmethod
    def from_env(env):
        return Config(
            node=env["WATCH_NODE"].rstrip("/"),
            public=env["WATCH_PUBLIC"].rstrip("/"),
            ccs=env.get("WATCH_CCS", "").rstrip("/"),
            channel=env["WATCH_CHANNEL"],
            rules=deployed_rules(json.loads(env.get("WATCH_RULES", "[]"))),
            deployments=tuple(env["WATCH_DEPLOYMENTS"].split()),
            warm_pod_file=env["WATCH_WARM_POD_FILE"],
            warm_pod_namespace=env["WATCH_WARM_POD_NAMESPACE"],
            changelog=Changelog.of(json.loads(env["WATCH_CHANGELOG"])) if env.get("WATCH_CHANGELOG") else None,
            rules_file=env.get("WATCH_RULES_FILE", ""),
        )


def fresh_state():
    return {"checks": {}, "alerted": {}, "unread": [], "streaks": {}, "outbox": [], "posts": [], "changelog": {}, "changelog_unread": [], "rules_file": {"file": None, "rows": [], "error": ""}}


def message_text(reading):
    match reading.seen:
        case "bad":
            return f"{MARKS[BAD]} {reading.label}: {reading.value}"
        case "ok":
            return f"{MARKS[OK]} {reading.label} is good again: {reading.value}"


def alert_item(reading, now_ms):
    posted_to = {"channel": reading.channel} if reading.channel else {}
    return {"id": f"watch-{reading.check.replace('/', '-')}-{reading.seen}-{now_ms}", "text": message_text(reading), "tried": 0, **posted_to}


def decide(state, readings, now_ms):
    checks = dict(state["checks"])
    unread_now = set(state["unread"])
    streaks = dict(state["streaks"])
    outbox = list(state["outbox"])
    for reading in readings:
        if reading.seen == UNREAD:
            streaks.pop(reading.check, None)
            if reading.check not in unread_now:
                say("check_unread", check=reading.check, detail=reading.value)
            unread_now.add(reading.check)
            continue
        unread_now.discard(reading.check)
        held = checks.get(reading.check)
        unchanged = held is not None and held["seen"] == reading.seen
        quiet_start = held is None and reading.seen == OK
        if unchanged:
            streaks.pop(reading.check, None)
            continue
        samples = streaks.get(reading.check, 0) + 1
        waits = samples < reading.after and not quiet_start
        if waits:
            streaks[reading.check] = samples
            say("turn_held", check=reading.check, seen=reading.seen, samples=samples, value=reading.value)
            continue
        streaks.pop(reading.check, None)
        checks[reading.check] = {"seen": reading.seen, "since": now_ms, "value": reading.value}
        if quiet_start:
            continue
        say("turned", check=reading.check, seen=reading.seen, value=reading.value)
        outbox.append(alert_item(reading, now_ms))
    return {**state, "checks": checks, "unread": sorted(unread_now), "streaks": streaks, "outbox": outbox}


def post_op(channel, item):
    paragraph = {"paragraph": [{"text": item["text"], "marks": []}]}
    return {"post_message": {"channel_id": channel, "message_id": item["id"], "blocks": [paragraph], "thread": None}}


def post_of(channel, item, thread):
    if not item.get("markdown"):
        return post_op(item.get("channel") or channel, item)
    return {"post": {"channel_id": item["channel"], "message_id": item["id"], "text": item["text"], "thread": thread}}


def thread_of(cli, item):
    if "under" not in item:
        return True, None
    found = cli.query("chat", {"message_by_id": {"message_id": item["under"]}}, confirmed=True).get("message")
    return found is not None, None if found is None else found["seq"]


def posted_already(cli, item):
    found = cli.query("chat", {"message_by_id": {"message_id": item["id"]}}, confirmed=True)
    return found.get("message") is not None


class Pager:
    def __init__(self, argv, runner=subprocess.run):
        self.argv = argv
        self.runner = runner

    def page(self, item):
        if not self.argv:
            say("page_unsent", id=item["id"], reason="no_pager")
            return {**item, "paged": True}
        item = {**item, "pages": item.get("pages", 0) + 1}
        done = self.runner(self.argv, input=item["text"].encode(), capture_output=True)
        if done.returncode != 0:
            if worth_a_line(item["pages"]):
                say("page_failed", id=item["id"], attempts=item["pages"], code=done.returncode, detail=done.stderr.decode(errors="replace").strip())
            return item
        say("paged", id=item["id"])
        return {**item, "paged": True}


def flush(cli, channel, outbox, pager):
    left = []
    down = set()
    for item in outbox:
        item = {**item, "tried": item["tried"] + 1}
        target = item.get("channel") or channel
        if target in down:
            if not item.get("paged"):
                item = pager.page(item)
            left.append(item)
            continue
        try:
            if posted_already(cli, item):
                say("alert_posted", id=item["id"])
                continue
            sent_before = item.get("sent", False)
            ready, thread = thread_of(cli, item)
            if not ready:
                left.append(item)
                continue
            cli.op("chat", post_of(channel, item, thread))
            item = {**item, "sent": True}
            problem = "sent, and no block carries it yet" if sent_before else None
        except Unread as error:
            problem = str(error)
            down.add(target)
        if problem is not None:
            if worth_a_line(item["tried"]):
                say("alert_unposted", id=item["id"], attempts=item["tried"], detail=problem)
            if not item.get("paged"):
                item = pager.page(item)
        left.append(item)
    return left


class Store:
    def __init__(self, path):
        self.path = path

    def load(self):
        return {**fresh_state(), **json.loads(self.path.read_text())} if self.path.exists() else fresh_state()

    def save(self, state):
        temp = self.path.with_suffix(".tmp")
        temp.write_text(json.dumps(state, sort_keys=True))
        temp.replace(self.path)


class Watch:
    def __init__(self, config, http, kube, cli, store, pager, clock=time.time, stat=os.statvfs):
        self.config = config
        self.pager = pager
        self.http = http
        self.kube = kube
        self.cli = cli
        self.store = store
        self.clock = clock
        self.stat = stat
        self.samples = []
        self.state = store.load()
        self.names = Names(cli)

    def rules(self):
        if not self.config.rules_file:
            return self.config.rules, []
        held, reading = rules_file_step(self.cli, self.config.rules_file, self.config.rules, self.state["rules_file"])
        self.state = {**self.state, "rules_file": held}
        return (*self.config.rules, *(Rule.of(row) for row in held["rows"])), [reading]

    def meter(self, now_ms):
        hour = now_ms // HOUR_MS
        try:
            now = meter_rows(self.cli, hour)
        except Unread as error:
            return unread("meter", "harness meter", f"harness did not answer: {error}"), None
        return Reading("meter", "harness meter", OK, f"{len(now)} conversations this UTC hour"), conversation_usage(now)

    def rule_readings(self, rules, rate, now_ms):
        held = {**{check: None for check in self.state["streaks"]}, **{check: row["seen"] for check, row in self.state["checks"].items()}}
        readings, judged, usage = [], [], None
        if any(rule.metric == HIT_RATE for rule in rules):
            meter_seen, usage = self.meter(now_ms)
            readings.append(meter_seen)
        for rule in rules:
            match rule.metric:
                case "block_rate":
                    readings.append(rate_judged(rule, rate, held.get(rule_check(rule))))
                case metric if metric in DISK_METRICS:
                    readings.append(disk_read(rule, self.stat, held.get(rule_check(rule))))
                case "conversation_hit_rate" if usage is not None:
                    judged.append((rule, usage))
                case "overdue_wakes":
                    readings.append(overdue_read(rule, self.cli, self.names, held.get(rule_check(rule))))
        return readings, judged

    def sample(self, now_ms):
        direct, height = status_reading("node", "node /v1/status", self.http, self.config.node)
        self.samples, rate = block_rate(self.samples, now_ms, height)
        api = api_reading(self.kube)
        rules, rules_seen = self.rules()
        readings = [direct, public_reading(self.http, self.config.public, direct), budget_read(self.cli), api, *rules_seen]
        if self.config.ccs:
            readings.append(ccs_reading(self.http, self.config.ccs))
        readings.extend(deployment_reading(self.kube, api, name) for name in self.config.deployments)
        if self.config.warm_pod_file:
            readings.append(warm_pod_reading(self.cli, self.kube, api, self.config.warm_pod_file, self.config.warm_pod_namespace))
        rule_seen, judged = self.rule_readings(rules, rate, now_ms)
        readings.extend(rule_seen)
        return readings, judged

    def tick(self):
        now_ms = int(self.clock() * 1000)
        readings, judged = self.sample(now_ms)
        self.state = hit_rate_step(decide(self.state, readings, now_ms), judged, self.names, now_ms)
        if self.config.changelog is not None:
            self.state = changelog_step(self.state, self.config.changelog, self.http, self.cli, now_ms)
        self.store.save(self.state)
        self.state = {**self.state, "outbox": flush(self.cli, self.config.channel, self.state["outbox"], self.pager)}
        self.store.save(self.state)
        self.state = {**self.state, "posts": flush(self.cli, self.config.channel, self.state["posts"], self.pager)}
        self.store.save(self.state)

    def run(self, pause=time.sleep):
        say("watching", channel=self.config.channel, deployments=list(self.config.deployments), warm_pod=self.config.warm_pod_file, rules=[rule.name for rule in self.config.rules], rules_file=self.config.rules_file)
        while True:
            began = self.clock()
            self.tick()
            pause(max(0.0, SAMPLE_S - (self.clock() - began)))


def parts(env):
    config = Config.from_env(env)
    http = Http()
    workspace = Path(env.get("WATCH_WORKSPACE") or tempfile.mkdtemp())
    workspace.mkdir(parents=True, exist_ok=True)
    cli = Cli(shlex.split(env.get("WATCH_DUCKTAPE", "ducktape")), config.node, workspace, Path(env.get("WATCH_KEYS", "/keys")))
    return config, http, Kube(http), cli, Pager(shlex.split(env.get("WATCH_PAGER", "")))


def main():
    env = os.environ
    config, http, kube, cli, pager = parts(env)
    store = Store(Path(env.get("WATCH_STATE", "/state")) / "state.json")
    match sys.argv[1:]:
        case []:
            Watch(config, http, kube, cli, store, pager).run()
        case ["once"]:
            readings, _ = Watch(config, http, kube, cli, store, pager).sample(int(time.time() * 1000))
            print(json.dumps([reading.__dict__ for reading in readings], indent=2))
        case other:
            sys.exit(f"usage: watch.py [once], not {' '.join(other)}")


if __name__ == "__main__":
    main()
