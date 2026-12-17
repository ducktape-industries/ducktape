#!/usr/bin/env bash
# A ducktape release's builds: `ops/release-ducktape.sh programs <out>` packs the programs a founding unpacks, `released-programs <out>` takes the pack and record PROGRAMS_CHANNEL publishes, `web <out>` packs the web app a node serves from the app checkout Forge pinned for this run, and `<target> <out>` builds the node and halo for one target, each stamped with the core commit it builds (DUCKTAPE_COMMIT), and ducktape-found, the founding CLI, from the app commit the web pack was built at (its app.commit), their paths neutral (ops/neutral-paths.sh) and checked in each binary.
# The release workflows run each in a check of its own; ops/README.md § A ducktape release says where the outputs are published.
set -euo pipefail
what=${1:?programs, released-programs, web, or the target triple to build for}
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
  make -C "$programs" -j"$(nproc)" wasm-founding
  "$programs/tools/release-pack.sh" "$out" "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/founding"
  core=$(git -C "$repo" rev-parse HEAD)
  core_time=$(git -C "$repo" show -s --format=%ct HEAD)
  python3 - "$out/release.json" "$core" "$core_time" <<'PY'
import json, sys
written, core, core_time = sys.argv[1], sys.argv[2], int(sys.argv[3])
packed = json.load(open(written))
open(written, "w").write(json.dumps({"commit": core, "time": core_time, **packed}) + "\n")
PY
  exit 0
fi

if [[ "$what" == released-programs ]]; then
  channel=${PROGRAMS_CHANNEL:?the release channel whose newest programs pack this release takes}
  curl -fsSL "$channel/release.json" -o "$scratch/channel.json"
  core=$(git -C "$repo" rev-parse HEAD)
  core_time=$(git -C "$repo" show -s --format=%ct HEAD)
  pack=$(python3 - "$scratch/channel.json" "$core" "$core_time" "$out/release.json" <<'PY'
import json, re, sys
channel, core, core_time, written = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
held = json.load(open(channel))
pack = held["pack"]
if not re.fullmatch(r"programs-[0-9a-f]{64}\.tar\.zst", pack):
    sys.exit(f"the channel names the pack {pack}, which is not programs-<sha256>.tar.zst")
record = {"commit": core, "time": core_time, "programs": held["programs"], "pack": pack}
record["programs_time"] = held["programs_time"] if "programs_time" in held else held["time"]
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
