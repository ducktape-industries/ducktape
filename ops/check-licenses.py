#!/usr/bin/env python3
# Every Cargo package of ours is under the license the root LICENSE holds, and every
# vendored crate keeps its own license text beside it.
import subprocess
import sys
import tomllib
from pathlib import Path, PurePath

OURS = "Apache-2.0"
VENDOR = PurePath("vendor")
STATED = (OURS, {"workspace": True})

listed = subprocess.run(["git", "ls-files", "-z"], check=True, capture_output=True, text=True)
tracked = [PurePath(path) for path in listed.stdout.split("\0") if path]
missing = []

for manifest in (path for path in tracked if path.name == "Cargo.toml" and VENDOR not in path.parents):
    read = tomllib.loads(Path(manifest).read_text())
    for name, table in (("package", read.get("package")), ("workspace.package", read.get("workspace", {}).get("package"))):
        if table is not None and table.get("license") not in STATED:
            missing.append(f'{manifest}: [{name}] states no license = "{OURS}"')

vendored = {path.parent for path in tracked if path.name == "Cargo.toml" and path.parent.parent == VENDOR}
licensed = {path.parent for path in tracked if path.name.startswith(("LICENSE", "COPYING"))}
missing += [f"{crate}: no LICENSE file, so its own license does not travel with it" for crate in sorted(vendored - licensed)]

print("\n".join(missing) or f"every package states {OURS}, every vendored crate carries its license")
sys.exit(bool(missing))
