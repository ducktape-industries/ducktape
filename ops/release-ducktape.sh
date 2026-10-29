#!/usr/bin/env bash
# A ducktape release's builds: `ops/release-ducktape.sh programs <out>` packs the programs a founding unpacks, `web <out>` the web app a node serves, and `<target> <out>` builds the node for one target, set to fetch both packs.
# The release-ducktape workflow runs each in a check of its own; ops/README.md § A ducktape release says where the outputs are published.
set -euo pipefail
what=${1:?programs, or the target triple to build for}
out=${2:?the folder the check keeps}
published=${DUCKTAPE_PUBLISHED:?the URL the release is published under}
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
mkdir -p "$out"
digest() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

if [[ "$what" == programs ]]; then
  work=$(mktemp -d)
  git clone --quiet "${PROGRAMS_REPO:?the programs repository}" "$work/programs"
  git -C "$work/programs" checkout --quiet --detach "${PROGRAMS_COMMIT:?the programs commit the release founds with}"
  make -C "$work/programs" wasm-founding
  founding="${CARGO_TARGET_DIR:-$work/programs/target}/wasm32-unknown-unknown/release/founding"
  dated=$(git -C "$work/programs" show -s --format=%ct HEAD)
  tar --sort=name --format=gnu --owner=0 --group=0 --numeric-owner --mtime="@$dated" \
    -C "$founding" -cf - . | zstd -q -19 -o "$out/programs.tar.zst"
  sha=$(digest "$out/programs.tar.zst" | cut -d' ' -f1)
  mv "$out/programs.tar.zst" "$out/programs-$sha.tar.zst"
  printf '%s\n' "$sha" > "$out/programs.sha256"
  core=$(git -C "$repo" rev-parse HEAD)
  core_time=$(git -C "$repo" show -s --format=%ct HEAD)
  printf '{"commit": "%s", "time": %s, "programs": "%s", "pack": "programs-%s.tar.zst"}\n' \
    "$core" "$core_time" "$PROGRAMS_COMMIT" "$sha" > "$out/release.json"
  echo "programs-$sha.tar.zst from programs $PROGRAMS_COMMIT"
  exit 0
fi

if [[ "$what" == web ]]; then
  work=$(mktemp -d)
  git clone --quiet "${APP_REPO:?the app repository}" "$work/app"
  git -C "$work/app" checkout --quiet --detach "${APP_COMMIT:?the app commit the web app is built from}"
  "$work/app/ops/web/build.sh" "$work/page"
  dated=$(git -C "$work/app" show -s --format=%ct HEAD)
  tar --sort=name --format=gnu --owner=0 --group=0 --numeric-owner --mtime="@$dated" \
    -C "$work/page" -cf - . | zstd -q -19 -o "$out/web.tar.zst"
  sha=$(digest "$out/web.tar.zst" | cut -d' ' -f1)
  mv "$out/web.tar.zst" "$out/web-$sha.tar.zst"
  printf '%s\n' "$sha" > "$out/web.sha256"
  echo "web-$sha.tar.zst from app $APP_COMMIT"
  exit 0
fi

case "$what" in
  x86_64-unknown-linux-gnu) name=ducktape-linux-x86_64 ;;
  aarch64-unknown-linux-gnu) name=ducktape-linux-aarch64 ;;
  aarch64-apple-darwin) name=ducktape-macos-aarch64 ;;
  *) echo "no release is built for $what" >&2; exit 1 ;;
esac
sha=$(cat "${NEEDS:?the outputs of the programs job}/programs/programs.sha256")
export DUCKTAPE_PROGRAMS_URL="$published/programs-$sha.tar.zst"
export DUCKTAPE_PROGRAMS_SHA256="$sha"
web_sha=$(cat "$NEEDS/web/web.sha256")
export DUCKTAPE_WEB_URL="$published/web-$web_sha.tar.zst"
export DUCKTAPE_WEB_SHA256="$web_sha"
if [[ "$what" == aarch64-unknown-linux-gnu && "$(uname -m)" != aarch64 ]]; then
  command -v aarch64-linux-gnu-gcc >/dev/null || {
    apt-get update -qq && apt-get install -y -qq gcc-aarch64-linux-gnu libc6-dev-arm64-cross
  }
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
  export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
fi
cd "$repo"
rustup target add "$what"
cargo build --locked --release -p node-bin --target "$what"
cp "${CARGO_TARGET_DIR:-$repo/target}/$what/release/ducktape" "$out/$name"
(cd "$out" && digest "$name" > "$name.sha256")
echo "$name, fetching $DUCKTAPE_PROGRAMS_URL and $DUCKTAPE_WEB_URL"
