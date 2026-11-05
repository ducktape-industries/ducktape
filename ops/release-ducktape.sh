#!/usr/bin/env bash
# A ducktape release's builds: `ops/release-ducktape.sh programs <out>` packs the programs a founding unpacks, `web <out>` the web app a node serves, and `<target> <out>` builds the node for one target, set to fetch both packs.
# The release-ducktape workflow runs each in a check of its own; ops/README.md § A ducktape release says where the outputs are published.
set -euo pipefail
what=${1:?programs, or the target triple to build for}
out=${2:?the folder the check keeps}
published=${DUCKTAPE_PUBLISHED:?the URL the release is published under}
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
mkdir -p "$out"
PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
export PATH
digest() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

if [[ "$what" == programs ]]; then
  work=$(mktemp -d)
  git clone --quiet "${PROGRAMS_REPO:?the programs repository}" "$work/programs"
  git -C "$work/programs" checkout --quiet --detach "${PROGRAMS_REV:?the programs commit or branch the release founds with}"
  programs_commit=$(git -C "$work/programs" rev-parse HEAD)
  git clone --quiet "${LAB_REPO:?the programs-lab repository}" "$work/lab"
  git -C "$work/lab" checkout --quiet --detach "${LAB_COMMIT:?the programs-lab commit the release offers}"
  CARGO_TARGET_DIR="$work/lab-target" make -C "$work/lab" wasm-packed
  packed="$work/lab-target/wasm32-unknown-unknown/release/packed"
  git clone --quiet "${BOARD_REPO:?the chief-main repository}" "$work/board"
  git -C "$work/board" checkout --quiet --detach "${BOARD_COMMIT:?the chief-main commit whose board the release offers}"
  CARGO_TARGET_DIR="$work/board-target" make -C "$work/board" pack OUT="$packed/board.wasm"
  make -C "$work/programs" wasm-founding PACKED="$packed"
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
sha=$(cat "${NEEDS:?the outputs of the programs job}/programs/programs.sha256")
export DUCKTAPE_PROGRAMS_URL="$published/programs-$sha.tar.zst"
export DUCKTAPE_PROGRAMS_SHA256="$sha"
web_sha=$(cat "$NEEDS/web/web.sha256")
export DUCKTAPE_WEB_URL="$published/web-$web_sha.tar.zst"
export DUCKTAPE_WEB_SHA256="$web_sha"
if [[ "$what" == aarch64-unknown-linux-gnu && "$(uname -m)" != aarch64 ]]; then
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
  export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
fi
cd "$repo"
cargo build --locked --release -p node-bin -p halo-bin --target "$what"
for binary in ducktape halo; do
  name=$binary-$platform
  cp "${CARGO_TARGET_DIR:-$repo/target}/$what/release/$binary" "$out/$name"
  (cd "$out" && digest "$name" > "$name.sha256")
done
echo "ducktape-$platform and halo-$platform, fetching $DUCKTAPE_PROGRAMS_URL and $DUCKTAPE_WEB_URL"
