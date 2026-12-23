#!/usr/bin/env bash
# A ducktape release's builds: `ops/release-ducktape.sh programs <out>` packs the programs a founding unpacks, offering the networks the file ANCHORS names, with the file COORDINATORS as the pack's `coordinators.toml`, and recording the commit that holds the two, `web <out>` packs the web app a node serves from the app checkout Forge pinned for this run, and `<target> <out>` builds the node and halo for one target, each stamped with the core commit it builds (DUCKTAPE_COMMIT), and ducktape-found, the founding CLI, from the app commit the web pack was built at (its app.commit), their paths neutral (ops/neutral-paths.sh) and checked in each binary. `founds <out>` founds a network with the node, the programs and the ducktape-found this release built, and fails when the founding does not finish.
# The release workflows run each in a check of its own; ops/README.md § A ducktape release says where the outputs are published.
set -euo pipefail
what=${1:?programs, web, founds, or the target triple to build for}
out=${2:?the folder the check keeps}
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
mkdir -p "$out"
PATH="$PATH:${CARGO_HOME:-$HOME/.cargo}/bin"
export PATH
scratch=$(mktemp -d "${TMPDIR:-/tmp}/release-ducktape.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
export CARGO_TARGET_DIR="$scratch/target" ZIG_GLOBAL_CACHE_DIR="$scratch/zig"
digest() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

if [[ "$what" == programs ]]; then
  programs="${WORK:?the workflow inputs}/programs"
  recommends=$(dirname "${ANCHORS:?the file naming the networks this pack recommends}")
  founding="$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/founding"
  make -C "$programs" -j"$(nproc)" wasm-founding
  cp "${COORDINATORS:?the file listing the coordinators a network founded from this pack starts with}" "$founding/coordinators.toml"
  "$programs/tools/release-pack.sh" "$out" "$founding"
  core=$(git -C "$repo" rev-parse HEAD)
  core_time=$(git -C "$repo" show -s --format=%ct HEAD)
  anchors=$(git -C "$recommends" rev-parse HEAD)
  anchors_time=$(git -C "$recommends" show -s --format=%ct HEAD)
  python3 - "$out/release.json" "$core" "$core_time" "$anchors" "$anchors_time" <<'PY'
import json, sys
written, core, core_time, anchors, anchors_time = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], int(sys.argv[5])
packed = json.load(open(written))
record = {"commit": core, "time": core_time, **packed, "anchors": anchors, "anchors_time": anchors_time}
open(written, "w").write(json.dumps(record) + "\n")
PY
  exit 0
fi

if [[ "$what" == founds ]]; then
  needs=${NEEDS:?the outputs of the programs and linux-x86_64 jobs}
  for binary in ducktape ducktape-found; do
    install -m 755 "$needs/linux-x86_64/$binary-linux-x86_64" "$scratch/$binary"
  done
  mkdir "$scratch/programs"
  zstd -q -dc < "$(echo "$needs"/programs/programs-*.tar.zst)" | tar -xf - -C "$scratch/programs"
  node=("$scratch/ducktape" --workspace "$scratch/node")
  address=$("${node[@]}" start | python3 -c 'import json, sys; print(json.load(sys.stdin)["address"])')
  found=("$scratch/ducktape-found" --node "$address" --workspace "$scratch/account" --code-file "$scratch/node/setup-code")
  export DUCKTAPE_PASSWORD=the-check-throws-this-away
  "${found[@]}" --found check --user check </dev/null | tee "$scratch/asked" || true
  at=$(sed -n 's/.* --at \([^ ]*\) --choose .*/\1/p' "$scratch/asked")
  ended=0
  "${found[@]}" --at "$at" --choose later </dev/null || ended=$?
  "${node[@]}" stop
  if [[ "$ended" != 0 ]]; then
    echo "ducktape-found of this release ended $ended on this release's own node and programs, where 0 says the founding is done: nobody could found a network with this release" >&2
    exit 1
  fi
  exit 0
fi

app=${WORK:?the workflow inputs}/app
app_commit=$(git -C "$app" rev-parse HEAD)
if [[ "$what" == web ]]; then
  "$app/ops/web/build.sh" "$scratch/page"
  dated=$(git -C "$app" show -s --format=%ct HEAD)
  tar --sort=name --format=gnu --owner=0 --group=0 --numeric-owner --mtime="@$dated" \
    -C "$scratch/page" -cf - . | zstd -q -19 -o "$out/web.tar.zst"
  sha=$(digest "$out/web.tar.zst" | cut -d' ' -f1)
  mv "$out/web.tar.zst" "$out/web-$sha.tar.zst"
  printf '%s\n' "$sha" > "$out/web.sha256"
  printf '%s\n' "$app_commit" > "$out/app.commit"
  printf '%s\n' "$dated" > "$out/app.time"
  echo "web-$sha.tar.zst from app $app_commit"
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
web_commit=$(cat "$NEEDS/web/app.commit")
if [[ "$app_commit" != "$web_commit" ]]; then
  echo "ducktape-found would use app $app_commit but the web pack uses $web_commit" >&2
  exit 1
fi
if [[ "$what" == *-linux-gnu ]]; then
  compiler="${TOOLCHAIN:?the toolchain folder}/bin/${what%%-*}-linux-gnu.2.28"
  triple=${what//-/_}
  export "CC_$triple=$compiler-cc" "CXX_$triple=$compiler-c++" "CARGO_TARGET_${triple^^}_LINKER=$compiler-cc"
fi
commit=$(git -C "$repo" rev-parse HEAD)
export DUCKTAPE_COMMIT="$commit"
DUCKTAPE_COMMIT_TIME=$(git -C "$repo" show -s --format=%ct HEAD)
export DUCKTAPE_COMMIT_TIME
cd "$repo"
source "$repo/ops/neutral-paths.sh"
neutral_paths_map "$app" /app
cargo build --locked --release -p node-bin -p halo-bin --target "$what"
(cd "$app" && cargo build --locked --release -p ducktape-found --target "$what")
for binary in ducktape halo ducktape-found; do
  name=$binary-$platform
  cp "${CARGO_TARGET_DIR:-$repo/target}/$what/release/$binary" "$out/$name"
  neutral_paths_check "$out/$name"
  (cd "$out" && digest "$name" > "$name.sha256")
done
echo "ducktape-$platform and halo-$platform of core $commit and ducktape-found-$platform of app $app_commit, founding from $published/release.json and fetching $DUCKTAPE_WEB_URL"
