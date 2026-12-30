#!/usr/bin/env python3
"""What a ducktape release costs to run while nobody uses it: founds a throwaway network with the release's own binaries,
joins halos to it and prints what the node, a halo and the coordinator they meet at each spent. ops/README.md § What a
release costs."""
import argparse
import ctypes
import json
import os
import platform
import re
import select
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import founding

PUBLISHED = "https://dl.ducktape.industries/ducktape"
MB = 1024 * 1024
UDP_AND_IP = 28
RUSAGE_INFO_V4 = 4
UUID_WORDS = 2
ENDS_EVERY_LINK = "close_all"
OF_THE_CALLER = ("DUCKTAPE_WORKSPACE", "DUCKTAPE_HOME", "DUCKTAPE_NODE", "DUCKTAPE_NETWORK")
ENV = {name: value for name, value in os.environ.items() if name not in OF_THE_CALLER}
ENV["DUCKTAPE_PASSWORD"] = "the-measurement-throws-this-away"
COLUMNS = {
    "cpu_percent": "CPU, % of a core",
    "wakes_per_s": "wakes a second",
    "own_mb": "own memory, MB",
    "mapped_mb": "mapped files, MB",
    "peak_mb": "peak, MB",
    "start_cpu_s": "CPU to come up, s",
    "disk_kb_per_s": "written, KB a second",
    "asked_kb_per_s": "asked to write, KB a second",
}
DISK = {"disk_kb_per_s": "written", "asked_kb_per_s": "asked"}
OF_A_RELEASE = {
    "node, CPU %": lambda record: record["rows"]["node, founded"]["cpu_percent"],
    "node, MB": lambda record: record["rows"]["node, founded"]["own_mb"],
    "node, GB written a day": lambda record: gb_a_day(record, "disk_kb_per_s"),
    "node, GB asked to write a day": lambda record: gb_a_day(record, "asked_kb_per_s"),
    "halo, CPU %": lambda record: record["rows"]["that halo, started again"]["cpu_percent"],
    "halo, MB": lambda record: record["rows"]["that halo, started again"]["own_mb"],
    "a coordinator's link, bytes a second": lambda record: record["relay"]["bytes_a_second_a_link"],
}


def said(*command, **kept):
    ran = subprocess.run([str(part) for part in command], capture_output=True, text=True, env=ENV, **kept)
    if ran.returncode:
        sys.exit(f"{command[0]} ended {ran.returncode}: {ran.stdout[-1500:]}{ran.stderr[-1500:]}")
    return ran.stdout


def spent_on_linux(pid):
    of_it = Path(f"/proc/{pid}")
    status = dict(line.split(":", 1) for line in (of_it / "status").read_text().splitlines())
    kilobytes = lambda name: int(status[name].split()[0]) / 1024
    wakes = 0
    for thread in (of_it / "task").iterdir():
        try:
            wakes += int(re.search(r"^voluntary_ctxt_switches:\s*(\d+)", (thread / "status").read_text(), re.M)[1])
        except FileNotFoundError:
            continue
    clock = (of_it / "stat").read_text().rsplit(")", 1)[1].split()
    disk = dict(line.split(": ") for line in (of_it / "io").read_text().splitlines())
    return {
        "cpu_s": (int(clock[11]) + int(clock[12])) / os.sysconf("SC_CLK_TCK"),
        "wakes": wakes,
        "own_mb": kilobytes("RssAnon"),
        "mapped_mb": kilobytes("RssFile"),
        "peak_mb": kilobytes("VmHWM"),
        "written": int(disk["write_bytes"]),
        "asked": int(disk["wchar"]),
    }


def spent_on_a_mac(pid):
    system = ctypes.CDLL(None)
    clock = (ctypes.c_uint32 * 2)()
    system.mach_timebase_info(clock)
    told = (ctypes.c_uint64 * 64)()
    if system.proc_pid_rusage(pid, RUSAGE_INFO_V4, told):
        sys.exit(f"macOS does not tell what process {pid} used")
    of = told[UUID_WORDS:]
    return {
        "cpu_s": (of[0] + of[1]) * clock[0] / clock[1] / 1e9,
        "wakes": of[2] + of[3],
        "own_mb": of[7] / MB,
        "peak_mb": of[28] / MB,
        "written": of[17],
        "asked": of[27],
    }


spent = spent_on_a_mac if sys.platform == "darwin" else spent_on_linux


class Counted:
    """A UDP way to the coordinator that counts what passes, so its bytes are told apart from the machine's."""

    def __init__(self, listens, coordinator):
        self.bytes = self.packets = 0
        self.links, self.heard = {}, set()
        self.inside = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.inside.bind(listens)
        threading.Thread(target=self.carry, args=(coordinator,), daemon=True).start()

    def count(self, datagram):
        self.bytes += len(datagram) + UDP_AND_IP
        self.packets += 1

    def carry(self, coordinator):
        whose = {}
        while True:
            for ready in select.select([self.inside, *whose], [], [])[0]:
                try:
                    datagram, sender = ready.recvfrom(65535)
                    self.count(datagram)
                    if ready is not self.inside:
                        self.inside.sendto(datagram, whose[ready])
                        continue
                    self.heard.add(sender)
                    if sender not in self.links:
                        way = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                        way.connect(coordinator)
                        self.links[sender], whose[way] = way, sender
                    self.links[sender].send(datagram)
                except OSError:
                    continue


def free_port(kind=socket.SOCK_DGRAM):
    with socket.socket(socket.AF_INET, kind) as asked:
        asked.bind(("", 0))
        return asked.getsockname()[1]


def own_address():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as asked:
        asked.connect(("192.0.2.1", 9))
        return asked.getsockname()[0]


def published(into):
    system = "macos" if sys.platform == "darwin" else "linux"
    machine = {"arm64": "aarch64"}.get(platform.machine(), platform.machine())
    get = lambda name, to: said("curl", "-fsSL", "-A", "ducktape-cost", "-o", to, f"{PUBLISHED}/{name}")
    for binary in ("ducktape", "halo", "ducktape-found"):
        get(f"{binary}-{system}-{machine}", into / binary)
        (into / binary).chmod(0o755)


class Network:
    def __init__(self, release, home):
        self.release, self.home, self.running = release, home, []
        self.ip, self.http = own_address(), free_port(socket.SOCK_STREAM)
        self.url = f"http://127.0.0.1:{self.http}"

    def start(self, name, binary, *flags):
        log = open(self.home / f"{name}.log", "w")
        command = [str(self.release / binary), "--workspace", name, *map(str, flags)]
        process = subprocess.Popen(command, stdout=log, stderr=log, env=ENV, cwd=self.home)
        process.log = self.home / f"{name}.log"
        self.running.append(process)
        return process

    def told(self, process, what):
        while True:
            found = re.search(what, process.log.read_text())
            if found:
                return found[1]
            if process.poll() is not None:
                sys.exit(f"{process.args[0]} ended {process.returncode}: {process.log.read_text()[-3000:]}")
            time.sleep(0.1)

    def answers(self):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as asked:
            return asked.connect_ex(("127.0.0.1", self.http)) == 0

    def coordinator(self):
        inside = (self.ip, free_port())
        http = free_port(socket.SOCK_STREAM)
        (self.home / "coordinator").mkdir()
        process = self.start(
            "coordinator", "halo", "--http", f"127.0.0.1:{http}", "--halo", "{}:{}".format(*inside), "coordinate"
        )
        key = self.told(process, r"key ([0-9a-f]{64})")
        at = (self.ip, free_port())
        return process, key, at, Counted(at, inside)

    def found(self, key, at):
        node = self.home / "node"
        node.mkdir()
        listed = 'sequence = 1\n\n[[list]]\nkey = "{}"\nat = "{}:{}"\n'
        (node / "coordinators.toml").write_text(listed.format(key, *at))
        halo = free_port()
        flags = ["run", "--http", f"127.0.0.1:{self.http}", "--halo", f"0.0.0.0:{halo}"]
        programs = self.release / "programs"
        packed = ["--programs", programs] if programs.is_dir() else []
        process = self.start("node", "ducktape", *flags, *packed)
        code = node / "setup-code"
        while not (code.exists() and self.answers()):
            self.told(process, r"()")
            time.sleep(0.1)
        asks = [self.release / "ducktape-found", "--node", self.url, "--workspace", self.home / "account"]
        ended = founding.founded("cost", [str(part) for part in [*asks, "--code-file", code]], ENV)
        if ended:
            sys.exit(f"the founding ended {ended}: {process.log.read_text()[-3000:]}")
        self.links_with_nobody(node)
        said(self.release / "ducktape", "--workspace", node, "halo", f"{self.ip}:{halo}")
        return process

    def links_with_nobody(self, node):
        ends = self.home / "ends-every-link"
        ends.write_bytes(bytes.fromhex(self.account("encode", "crosspond", ENDS_EVERY_LINK)))
        said(self.release / "ducktape", "--workspace", node, "vote", "role", "crosspond", ends)

    def halo(self, name, *joining):
        http, udp = free_port(socket.SOCK_STREAM), free_port()
        return self.start(name, "halo", "--http", f"127.0.0.1:{http}", "--halo", f"0.0.0.0:{udp}", *joining)

    def account(self, verb, program, asked, *more):
        account = [self.release / "ducktape", "--workspace", self.home / "account", "--node", self.url]
        return said(*account, verb, program, json.dumps(asked), *more)

    def placed_on(self, key):
        """Each program placed on `key`, with what the computer's owner lets it do there: None where its halo keeps no yes for each program, but one list for them all (`allowed_on`)."""
        page = {"does": {"node": key, "after": None, "limit": 100}}
        does = json.loads(self.account("query", "halo", page))["does"]["programs"]
        return {row["program"]: row.get("may") for row in does if row["stands"]}

    def allowed_on(self, key):
        return json.loads(self.account("query", "halo", {"hosting": {"key": key}}))["hosting"]["allowed"]

    def stop(self):
        for process in reversed(self.running):
            if process.poll() is None:
                process.send_signal(signal.SIGTERM)
        for process in self.running:
            process.wait()


def over(process, seconds):
    began, before = time.time(), spent(process.pid)
    time.sleep(seconds)
    took, after = time.time() - began, spent(process.pid)
    a_second = lambda name: (after[name] - before[name]) / took
    row = {"cpu_percent": 100 * a_second("cpu_s"), "wakes_per_s": a_second("wakes"), "start_cpu_s": before["cpu_s"]}
    row |= {name: after[name] for name in ("own_mb", "mapped_mb", "peak_mb") if name in after}
    row |= {name: a_second(of) / 1024 for name, of in DISK.items()}
    return {name: round(value, 3) for name, value in row.items()}


def measured(release, home, seconds, settle, links):
    network = Network(release, home)
    rows = {}
    try:
        coordinator, key, at, way = network.coordinator()
        node = network.found(key, at)
        time.sleep(settle)
        node_from, node_before = time.time(), spent(node.pid)
        rows["node, founded"] = over(node, seconds)

        halo = network.halo("halo", "--join", network.url, "--owner", "1")
        mine = network.told(halo, r"key ([0-9a-f]{64})")
        listed = network.account("query", "halo", {"nodes": {"after": None, "limit": 2}})
        theirs = next(key for key in re.findall(r'"key":\s*"([0-9a-f]{64})"', listed) if key != mine)
        time.sleep(settle)
        rows["halo, nothing placed"] = over(halo, seconds)

        programs = network.placed_on(theirs)
        network.account("op", "halo", {"claim": {"node": mine}}, "--land")
        if None in programs.values():
            allowing = {"change_allowed": {"node": mine, "add": network.allowed_on(theirs), "remove": []}}
            network.account("op", "halo", allowing, "--land")
        for program, may in programs.items():
            if may:
                allowing = {"allow_program": {"node": mine, "program": program, "add": may, "remove": []}}
                network.account("op", "halo", allowing, "--land")
            place = {"place_on": {"folder": None, "node": mine, "program": program}}
            network.account("op", "halo", place, "--land")
        time.sleep(settle)
        rows[f"halo, {len(programs)} programs just placed"] = over(halo, seconds)

        halo.send_signal(signal.SIGTERM)
        halo.wait()
        halo = network.halo("halo")
        time.sleep(settle)
        rows["that halo, started again"] = over(halo, seconds)

        held, bytes_before = len(way.links), way.bytes
        own_before = spent(coordinator.pid)["own_mb"]
        for at_link in range(links):
            network.halo(f"guest-{at_link}", "--join", network.url, "--owner", "1")
        time.sleep(settle)
        made = len(way.links) - held
        made_with = (way.bytes - bytes_before) / made
        bytes_before, packets_before, way.heard = way.bytes, way.packets, set()
        rows["coordinator, all its links"] = over(coordinator, seconds)
        relay = {
            "links": len(way.heard),
            "bytes_a_second_a_link": round((way.bytes - bytes_before) / seconds / len(way.heard), 1),
            "packets_a_second_a_link": round((way.packets - packets_before) / seconds / len(way.heard), 2),
            "kb_of_memory_a_link": round((spent(coordinator.pid)["own_mb"] - own_before) * 1024 / made, 1),
            "bytes_a_link_made": round(made_with),
        }
        node_took, node_after = time.time() - node_from, spent(node.pid)
        for name, of in DISK.items():
            rows["node, founded"][name] = round((node_after[of] - node_before[of]) / 1024 / node_took, 3)
    finally:
        network.stop()
    return rows, relay, list(programs)


def gb_a_day(record, name):
    a_second = record["rows"]["node, founded"].get(name)
    return a_second and a_second * 1024 * 86400 / 1e9


def gb_told_a_day(name, *records):
    counted = [gb_a_day(record, name) for record in records if record]
    return [f"{gb:.1f}" for gb in counted if gb is not None]


def table(record, against):
    named = [name for name in COLUMNS if any(name in row for row in record["rows"].values())]
    lines = ["| | " + " | ".join(COLUMNS[name] for name in named) + " |", "|---" * (len(named) + 1) + "|"]
    for what, row in record["rows"].items():
        was = against["rows"].get(what, {}) if against else {}
        cells = [f"{was[name]:g} → {row[name]:g}" if name in was else f"{row.get(name, '')}" for name in named]
        lines.append(f"| {what} | " + " | ".join(cells) + " |")
    asked, wrote = (" → ".join(gb_told_a_day(name, against, record)) for name in ("asked_kb_per_s", "disk_kb_per_s"))
    lines += ["", f"A node nobody uses asks to write {asked} GB a day; its disk writes {wrote} GB."]
    lines += ["", "| a coordinator's link | |", "|---|---|"]
    for name, value in record["relay"].items():
        was = f"{against['relay'][name]:g} → " if against else ""
        lines.append(f"| {name.replace('_', ' ')} | {was}{value:g} |")
    return "\n".join(lines)


def listed(releases):
    lines = ["| release | " + " | ".join(OF_A_RELEASE) + " | machine |", "|---" * (len(OF_A_RELEASE) + 2) + "|"]
    for record in releases:
        read = [of(record) for of in OF_A_RELEASE.values()]
        cells = ["" if value is None else f"{value:.4g}" for value in read]
        lines.append(f"| {record['version']} | " + " | ".join(cells) + f" | {record['machine']} |")
    return "\n".join(lines)


def joined(releases, record):
    same = [one for one in releases if one["machine"] == record["machine"]]
    return [*releases, record], same[-1] if same else None


def machine(scratch):
    usable = len(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else os.cpu_count()
    if sys.platform == "darwin":
        return f"{said('sysctl', '-n', 'machdep.cpu.brand_string').strip()}, {usable} cores, macOS"
    model = re.search(r"^model name\s*:\s*(.+)", Path("/proc/cpuinfo").read_text(), re.M)
    processor = model[1] if model else platform.machine()
    return f"{processor}, {usable} cores, {said('stat', '-f', '-c', '%T', scratch).strip()}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release", help="stable, or a folder holding ducktape, halo, ducktape-found and programs/")
    parser.add_argument("--keep", type=Path, help="write the measurement here as JSON")
    parser.add_argument("--against", type=Path, help="an earlier measurement kept so, shown beside this one")
    parser.add_argument("--releases", type=Path, help="the releases measured before, a JSON list this one joins")
    parser.add_argument("--seconds", type=int, default=120, help="how long each part is measured")
    parser.add_argument("--settle", type=int, default=60, help="how long each part is left alone first")
    parser.add_argument("--links", type=int, default=8, help="how many more halos the coordinator holds")
    asked = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="cost-") as scratch:
        scratch = Path(scratch)
        release = Path(asked.release)
        if asked.release == "stable":
            release = scratch / "release"
            release.mkdir()
            published(release)
        rows, relay, programs = measured(release.resolve(), scratch.resolve(), asked.seconds, asked.settle, asked.links)
        version = said(release.resolve() / "ducktape", "--version").strip()
        on = machine(scratch)
    record = {
        "version": version,
        "machine": on,
        "programs": programs,
        "rows": rows,
        "relay": relay,
    }
    if asked.keep:
        asked.keep.write_text(json.dumps(record, indent=1) + "\n")
    against = json.loads(asked.against.read_text()) if asked.against else None
    if asked.releases:
        releases, beside = joined(json.loads(asked.releases.read_text()), record)
        against = against or beside
        asked.releases.write_text(json.dumps(releases, indent=1) + "\n")
        print(f"{listed(releases)}\n")
    print(f"{version}, {on}; placed: {', '.join(programs)}")
    print(f"beside {against['version']}\n" if against else "")
    print(table(record, against))


if __name__ == "__main__":
    main()
