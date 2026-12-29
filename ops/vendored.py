#!/usr/bin/env python3
"""The arguments with which cargo tests every vendored crate two commits differ in or that is built on one they differ in,
and nothing where they differ in none: a crate they leave as it is, with all it is built on, passes as it passed before.
`vendor/Cargo.toml` and the lock beside it reach every crate, and so does what runs these tests."""
import json
import subprocess
import sys
from pathlib import Path, PurePath

MANIFEST = "vendor/Cargo.toml"
REACH_ALL = {PurePath(path) for path in (MANIFEST, "vendor/Cargo.lock", ".forge/workflows/gates.toml", "ops/vendored.py")}
MOCKS = "mocks"


def reached(graph, files):
    """`files` are the paths that differ, from the repository's root, and `graph` is what `cargo metadata` says of the
    vendored workspace, its manifests' paths from that root too."""
    members = set(graph["workspace_members"])
    ours = {package["id"]: PurePath(package["manifest_path"]).parent for package in graph["packages"] if package["source"] is None}
    if REACH_ALL & set(files):
        return members
    found = {package for package, folder in ours.items() if any(folder in file.parents for file in files)}
    while grown := {node["id"] for node in graph["resolve"]["nodes"] if found & set(node["dependencies"])} - found:
        found |= grown
    return members & found


def arguments(graph, crates):
    chosen = sorted((package["name"], MOCKS in package["features"]) for package in graph["packages"] if package["id"] in crates)
    mocked = [f"{name}/{MOCKS}" for name, has_mocks in chosen if has_mocks]
    named = [word for name, _ in chosen for word in ("--package", name)]
    return named + (["--features", ",".join(mocked)] if mocked else [])


def main(before, after):
    said = lambda *command: subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout
    files = [PurePath(path) for path in said("git", "diff", "--name-only", "--no-renames", "-z", before, after).split("\0") if path]
    graph = json.loads(said("cargo", "metadata", "--manifest-path", MANIFEST, "--locked", "--format-version", "1"))
    for package in graph["packages"]:
        if package["source"] is None:
            package["manifest_path"] = Path(package["manifest_path"]).relative_to(Path.cwd())
    print(*arguments(graph, reached(graph, files)))


if __name__ == "__main__":
    main(*sys.argv[1:])
