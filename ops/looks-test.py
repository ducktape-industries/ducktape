"""Loads looks.c into a program written with Rust's std, as a test program is, and reads what it wrote down."""
import os
import pathlib
import subprocess
import tempfile

LOOKS = pathlib.Path(__file__).with_name("looks.c").resolve()
PROGRAM = """
use std::{env, fs, path::Path, process::Command, thread};
fn main() {
    let ways: [(&str, fn(&str)); 13] = [
        ("read", |at| drop(fs::read(at))),
        ("list", |at| drop(fs::read_dir(at))),
        ("metadata", |at| drop(fs::metadata(at))),
        ("symlink_metadata", |at| drop(fs::symlink_metadata(at))),
        ("exists", |at| assert!(Path::new(at).exists() == at.ends_with("file"))),
        ("canonicalize", |at| drop(fs::canonicalize(at))),
        ("read_link", |at| drop(fs::read_link(at))),
        ("hard_link", |at| drop(fs::hard_link(at, "../linked"))),
        ("beside", |at| { env::set_current_dir("held").unwrap(); drop(fs::read(at)) }),
        ("many", |at| thread::scope(|all| for n in 0..64 { all.spawn(move || for _ in 0..64 { drop(fs::metadata(format!("{at}{n}"))) }); })),
        ("variable", |name| drop(env::var(name))),
        ("fails", |at| assert_eq!(fs::read(at).unwrap_err().raw_os_error(), Some(2))),
        ("starts", |at| { drop(fs::read(at)); drop(Command::new("true").env_clear().status()) }),
    ];
    let said: Vec<String> = env::args().collect();
    ways.iter().find(|(name, _)| *name == said[1]).unwrap().1(&said[2]);
}
"""


def looked(root, way, path):
    """What the program looked at, but for what Rust's std asks the environment as any program starts."""
    at = root / "looked-at"
    at.write_bytes(b"?")
    env = os.environ | {"LD_PRELOAD": f"{root}/looks.so", "LOOKED_AT": str(at), "LOOKED_UNDER": f"{root}/work:{root}/built"}
    subprocess.run([root / "program", way, path], check=True, cwd=root / "work", env=env)
    are_all, words = at.read_bytes()[:1], at.read_bytes()[1:]
    if are_all == b"!":
        return None
    *paths, end = words.split(b"\0")
    assert (are_all, end) == (b"\0", b""), words
    return {os.fsdecode(path) for path in paths if not path.startswith(b"=RUST_")}


with tempfile.TemporaryDirectory() as temp:
    root = pathlib.Path(temp).resolve()
    (root / "work/held/folder").mkdir(parents=True)
    (root / "work/held/file").write_text("held")
    (root / "worked").write_text("beside the folder")
    (root / "link").symlink_to("work/held/file")
    (root / "program.rs").write_text(PROGRAM)
    subprocess.run(["rustc", "--edition=2024", "-o", root / "program", root / "program.rs"], check=True)
    subprocess.run(["cc", "-shared", "-fPIC", "-o", root / "looks.so", LOOKS], check=True)
    held = f"{root}/work/held"
    assert looked(root, "variable", "ASKED") == {"=ASKED"}
    print("a name the program asks its environment for is written down")

    for way in ("read", "metadata", "symlink_metadata", "exists", "canonicalize", "read_link", "hard_link"):
        for path in (f"{held}/file", f"{held}/absent"):
            assert looked(root, way, path) == {path}, (way, path)
    print("a file is written down however it is asked after, and so is one that is not there")

    assert looked(root, "list", f"{held}/folder") == {f"{held}/folder"}
    print("a folder that is listed is written down")

    assert looked(root, "read", "held/file") == {f"{held}/file"}
    assert looked(root, "beside", "../held/file") == {f"{held}/../held/file", f"{held}/file"}
    print("a path from the program's folder is written whole, and with where the file lies")

    assert looked(root, "read", f"{root}/link") == {f"{held}/file"}
    print("a file opened through a link from elsewhere is written down where it lies")

    for path in (f"{root}/worked", f"{root}/absent", "/etc/passwd"):
        assert looked(root, "read", path) == set(), path
    print("a path outside the folders is not")

    assert looked(root, "many", f"{held}/") == {f"{held}/{n}" for n in range(64)}
    print("what many threads look at at once is written down whole")

    assert looked(root, "fails", f"{held}/absent") == {f"{held}/absent"}
    print("a program reads the error it would have")

    assert looked(root, "starts", f"{held}/file") is None
    print("of a program that starts another nobody knows")
