"""On a Mac, build-core.sh builds with the SDK that Mac's xcrun names, whatever SDKROOT its caller had, tells the linker to write no debug map, whose paths would reach the binary's LC_UUID, and builds nothing with other Apple tools than the ones asked for."""
import json
import os
import pathlib
import subprocess
import tempfile

SCRIPT = pathlib.Path(__file__).with_name("build-core.sh").resolve()
TOOLS = {
    "uname": """#!/bin/sh
if [ "$1" = -s ]; then echo Darwin; else echo arm64; fi
""",
    "xcrun": """#!/bin/sh
case "$*" in
  "clang --version") echo "Apple clang version 21.0.0 (clang-1.2.3)" ;;
  "ld -v") echo "@(#)PROGRAM:ld PROJECT:ld-4.5" ;;
  "--sdk macosx --show-sdk-build-version") echo 6A7 ;;
  "--sdk macosx --show-sdk-path") echo /this/mac/sdk ;;
  *) exit 1 ;;
esac
""",
    "cargo": """#!/bin/sh
if [ "$1" = run ]; then echo 9; exit 0; fi
echo "$SDKROOT" >> "$TMPDIR/built"
echo "$RUSTFLAGS" >> "$TMPDIR/flags"
mkdir -p "$CARGO_TARGET_DIR/aarch64-apple-darwin/release"
for binary in ducktape halo; do echo "$binary" > "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/$binary"; done
""",
}
THIS_MAC = "clang-1.2.3 ld-4.5 sdk-6A7"


def builds(**asked):
    with tempfile.TemporaryDirectory() as temp:
        root = pathlib.Path(temp)
        tools, out = root / "toolchain" / "bin", root / "out"
        tools.mkdir(parents=True)
        (root / "toolchain" / "env").write_text("")
        for name, text in TOOLS.items():
            (tools / name).write_text(text)
            (tools / name).chmod(0o755)
        env = {
            **os.environ, "PATH": f"{tools}:{os.environ['PATH']}", "TOOLCHAIN": str(root / "toolchain"), "TMPDIR": temp,
            "CARGO_TARGET_DIR": str(root / "target"), "DUCKTAPE_PUBLISHED": "https://releases", "SDKROOT": "/another/sdk", **asked,
        }
        ran = subprocess.run([SCRIPT, str(out)], env=env, capture_output=True, text=True)
        assert ran.returncode == 0, ran.stderr
        built, flags = root / "built", root / "flags"
        assert not flags.exists() or "-Clink-arg=-Wl,-S" in flags.read_text().split(), flags.read_text()
        source = out / "source.json"
        return built.read_text() if built.exists() else None, json.loads(source.read_text()) if source.exists() else None


sdk, source = builds()
assert sdk == "/this/mac/sdk\n", sdk
assert source == {"executes": 9, "inputs": {"DUCKTAPE_PUBLISHED": "https://releases", "DUCKTAPE_APPLE_TOOLS": THIS_MAC}}, source
assert builds(DUCKTAPE_APPLE_TOOLS=THIS_MAC)[0] == sdk
assert builds(DUCKTAPE_APPLE_TOOLS="clang-0 ld-0 sdk-0") == (None, None)
