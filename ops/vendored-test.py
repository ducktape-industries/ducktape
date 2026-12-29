"""A commit reaches the vendored crates it touches and those built on them, at any depth and through a crate of ours, and
no other. What every crate's build reads reaches all of them, and a commit that touches none reaches nothing."""
import importlib.util
import pathlib

spec = importlib.util.spec_from_file_location("vendored", pathlib.Path(__file__).parent / "vendored.py")
vendored = importlib.util.module_from_spec(spec)
spec.loader.exec_module(vendored)

BUILT_ON = {
    "disk": ["codec"],
    "mesh": ["lanes"],
    "engine": ["mesh", "disk"],
    "link": ["codec"],
    "lanes": ["codec"],
    "codec": [],
}
MEMBERS = ["disk", "mesh", "engine", "link"]
FOLDER = {"lanes": "crates/networking/lanes", "codec": "registry/codec"}
MOCKED = {"mesh", "engine"}
GRAPH = {
    "workspace_members": MEMBERS,
    "packages": [
        {
            "id": crate,
            "name": crate,
            "source": "registry" if crate == "codec" else None,
            "manifest_path": f"{FOLDER.get(crate, f'vendor/{crate}')}/Cargo.toml",
            "features": {"mocks": []} if crate in MOCKED else {},
        }
        for crate in BUILT_ON
    ],
    "resolve": {"nodes": [{"id": crate, "dependencies": on} for crate, on in BUILT_ON.items()]},
}


def asked(*files):
    return " ".join(vendored.arguments(GRAPH, vendored.reached(GRAPH, [pathlib.PurePath(file) for file in files])))


ENGINE = "--package engine --features engine/mocks"
ALL = "--package disk --package engine --package link --package mesh --features engine/mocks,mesh/mocks"
CASES = {
    "one nothing is built on": (["vendor/link/src/connection/mod.rs"], "--package link"),
    "the one built on the others": (["vendor/engine/src/lib.rs"], ENGINE),
    "one another is built on": (["vendor/disk/src/lib.rs"], f"--package disk {ENGINE}"),
    "a crate of ours that two are built on": (
        ["crates/networking/lanes/src/lib.rs"],
        "--package engine --package mesh --features engine/mocks,mesh/mocks",
    ),
    "the lock they build with": (["vendor/Cargo.lock"], ALL),
    "the step that runs them": ([".forge/workflows/gates.toml"], ALL),
    "words beside them and code of ours": (["vendor/README.md", "vendor/linked/src/lib.rs", "bin/node/src/main.rs"], ""),
}

for what, (files, wanted) in CASES.items():
    assert asked(*files) == wanted, f"{what}: {asked(*files)!r}, not {wanted!r}"
print(f"{len(CASES)} commits reach the vendored crates they should")
