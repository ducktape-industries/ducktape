#!/usr/bin/env bash
# A ducktape release's builds: `ops/release-ducktape.sh programs <out>` packs the programs a founding unpacks, `released-programs <out>` takes the pack and record PROGRAMS_CHANNEL publishes, `web <out>` packs the web app a node serves, and `<target> <out>` builds the node for one target.
# The release workflows run each in a check of its own; ops/README.md § A ducktape release says where the outputs are published.
set -euo pipefail
what=${1:?programs, released-programs, web, or the target triple to build for}
out=${2:?the folder the check keeps}
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
mkdir -p "$out"
PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
export PATH
digest() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}
fetched() {
  git init --quiet "$3"
  git -C "$3" fetch --quiet --depth 1 "$1" "$2"
  git -C "$3" checkout --quiet --detach FETCH_HEAD
}

if [[ "$what" == programs ]]; then
  work=$(mktemp -d)
  fetched "${PROGRAMS_REPO:?the programs repository}" "${PROGRAMS_REV:?the programs commit or branch the release founds with}" "$work/programs"
  programs_commit=$(git -C "$work/programs" rev-parse HEAD)
  fetched "${LAB_REPO:?the programs-lab repository}" "${LAB_COMMIT:?the programs-lab commit the release offers}" "$work/lab"
  CARGO_TARGET_DIR="$work/lab-target" make -C "$work/lab" -j"$(nproc)" wasm-packed
  packed="$work/lab-target/wasm32-unknown-unknown/release/packed"
  fetched "${BOARD_REPO:?the chief-main repository}" "${BOARD_COMMIT:?the chief-main commit whose board the release offers}" "$work/board"
  CARGO_TARGET_DIR="$work/board-target" make -C "$work/board" -j"$(nproc)" pack OUT="$packed/board.wasm"
  make -C "$work/programs" -j"$(nproc)" wasm-founding PACKED="$packed"
  founding="${CARGO_TARGET_DIR:-$work/programs/target}/wasm32-unknown-unknown/release/founding"
  dated=$(git -C "$work/programs" show -s --format=%ct HEAD)
  tar --sort=name --format=gnu --owner=0 --group=0 --numeric-owner --mtime="@$dated" \
    -C "$founding" -cf - . | zstd -q -19 -o "$out/programs.tar.zst"
  sha=$(digest "$out/programs.tar.zst" | cut -d' ' -f1)
  mv "$out/programs.tar.zst" "$out/programs-$sha.tar.zst"
  printf '%s\n' "$sha" > "$out/programs.sha256"
  core=$(git -C "$repo" rev-parse HEAD)
  core_time=$(git -C "$repo" show -s --format=%ct HEAD)
  printf '{"commit": "%s", "time": %s, "programs": "%s", "lab": "%s", "board": "%s", "pack": "programs-%s.tar.zst"}\n' \
    "$core" "$core_time" "$programs_commit" "$LAB_COMMIT" "$BOARD_COMMIT" "$sha" > "$out/release.json"
  echo "programs-$sha.tar.zst from programs $programs_commit"
  exit 0
fi

if [[ "$what" == released-programs ]]; then
  channel=${PROGRAMS_CHANNEL:?the release channel whose newest programs pack this release takes}
  work=$(mktemp -d)
  curl -fsSL "$channel/release.json" -o "$work/channel.json"
  core=$(git -C "$repo" rev-parse HEAD)
  core_time=$(git -C "$repo" show -s --format=%ct HEAD)
  pack=$(python3 - "$work/channel.json" "$core" "$core_time" "$out/release.json" <<'PY'
import json, re, sys
channel, core, core_time, written = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
held = json.load(open(channel))
pack = held["pack"]
if not re.fullmatch(r"programs-[0-9a-f]{64}\.tar\.zst", pack):
    sys.exit(f"the channel names the pack {pack}, which is not programs-<sha256>.tar.zst")
record = {"commit": core, "time": core_time, "programs": held["programs"], "lab": held["lab"], "board": held["board"], "pack": pack}
open(written, "w").write(json.dumps(record) + "\n")
print(pack)
PY
)
  sha=${pack#programs-}
  sha=${sha%.tar.zst}
  curl -fsSL "$channel/$pack" -o "$out/$pack"
  held=$(digest "$out/$pack" | cut -d' ' -f1)
  if [[ "$held" != "$sha" ]]; then
    echo "$channel/$pack answered bytes of sha256 $held" >&2
    exit 1
  fi
  printf '%s\n' "$sha" > "$out/programs.sha256"
  echo "$pack from $channel"
  exit 0
fi

if [[ "$what" == web ]]; then
  work=$(mktemp -d)
  git clone --quiet "${APP_REPO:?the app repository}" "$work/app"
  git -C "$work/app" checkout --quiet --detach "${APP_REV:?the app commit or branch the web app is built from}"
  "$work/app/ops/web/build.sh" "$work/page"
  dated=$(git -C "$work/app" show -s --format=%ct HEAD)
  tar --sort=name --format=gnu --owner=0 --group=0 --numeric-owner --mtime="@$dated" \
    -C "$work/page" -cf - . | zstd -q -19 -o "$out/web.tar.zst"
  sha=$(digest "$out/web.tar.zst" | cut -d' ' -f1)
  mv "$out/web.tar.zst" "$out/web-$sha.tar.zst"
  printf '%s\n' "$sha" > "$out/web.sha256"
  echo "web-$sha.tar.zst from app $(git -C "$work/app" rev-parse HEAD)"
  exit 0
fi

case "$what" in
  x86_64-unknown-linux-gnu) platform=linux-x86_64 ;;
  aarch64-unknown-linux-gnu) platform=linux-aarch64 ;;
  aarch64-apple-darwin) platform=macos-aarch64 ;;
  *) echo "no release is built for $what" >&2; exit 1 ;;
esac
published=${DUCKTAPE_PUBLISHED:?the release channel the node founds from and fetches its web app under}
web_sha=$(cat "${NEEDS:?the outputs of the web job}/web/web.sha256")
export DUCKTAPE_WEB_URL="$published/web-$web_sha.tar.zst"
export DUCKTAPE_WEB_SHA256="$web_sha"
glibc=2.28
build=build
target=$what
if [[ "$what" == *-linux-gnu ]]; then
  build=zigbuild
  target=$what.$glibc
fi
cd "$repo"
cargo "$build" --locked --release -p node-bin -p halo-bin --target "$target"
for binary in ducktape halo; do
  name=$binary-$platform
  cp "${CARGO_TARGET_DIR:-$repo/target}/$what/release/$binary" "$out/$name"
  (cd "$out" && digest "$name" > "$name.sha256")
done
echo "ducktape-$platform and halo-$platform, founding from $published/release.json and fetching $DUCKTAPE_WEB_URL"
