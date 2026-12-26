#!/usr/bin/env python3
# Holds vendor/Cargo.lock to the versions the root Cargo.lock ships. vendor/ is a workspace of its own so that the
# patched crates' own tests run (.forge/workflows/vendored.toml), and a workspace has a lock of its own. The root
# lock owns the versions: a crate cargo would build once for both (the same major version, or the same minor below
# 1.0) is held at one version from one source, or those tests run on what we don't ship. A crate they alone use is
# in that lock alone, and may ask for a newer one than we ship: NEWER says who asks, and for what.
import sys
import tomllib
from pathlib import Path

COPY = "vendor/Cargo.lock"
NEWER = {"cc": "commonware-allocator, which the vendored benchmarks link, asks for 1.2.67"}


def built_once(version):
    numbers = version.split("+")[0].split("-")[0].split(".")
    return numbers[: next((at for at, number in enumerate(numbers, 1) if number != "0"), len(numbers))]


def held(lock):
    packages = tomllib.loads(Path(lock).read_text())["package"]
    return {(it["name"], *built_once(it["version"])): f'{it["version"]} from {it.get("source", "this repository")}' for it in packages}


ships = held("Cargo.lock")
apart = sorted((crate[0], ships[crate], has) for crate, has in held(COPY).items() if ships.get(crate, has) != has)
wrong = [f"{name}: we ship {shipped}, {COPY} holds {has}" for name, shipped, has in apart if name not in NEWER]
if wrong:
    wrong += [
        f"derive it again: cp Cargo.lock {COPY} && cargo metadata --format-version 1 --manifest-path vendor/Cargo.toml > /dev/null",
        "and hold back what is still named: cargo update --manifest-path vendor/Cargo.toml -p <crate> --precise <what we ship>",
    ]
wrong += [f"{name}: {COPY} holds what we ship, so NEWER names it for nothing" for name in sorted(NEWER.keys() - {crate[0] for crate in apart})]
print("\n".join(wrong) or f"{COPY} holds the versions we ship")
sys.exit(bool(wrong))
