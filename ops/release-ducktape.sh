#!/usr/bin/env bash
# A ducktape release's builds: `ops/release-ducktape.sh core-<platform> <out>` builds the node and halo for one platform and nothing else, for the network that takes them before any other, `web <out>` packs the web app from the app checkout Forge pinned for this run, `codes <out>` fetches the released codes the file CODES lists with the script CARRIED, from the network this run reaches, `founding <out>` builds the programs a founding unpacks, offering the networks the file ANCHORS names and founding those codes, `programs <out>` builds nothing and packs what `founding` and `web` made, with the file COORDINATORS as the pack's `coordinators.toml` and as `coordinators` in release.json, recording the commit that holds ANCHORS and COORDINATORS, the one that holds CODES and the app commit of the web app (where `ran` left the channel's release, ops/next.py, `codes` and `founding` make nothing and `programs` hands on the pack that release names), and `<target> <out>` builds the node and halo for one target (ops/build-core.sh, which leaves source.json beside them), git-remote-duck alone, ducktape-found, the founding CLI, and ducktape-screens, which draws an app's screens for whoever builds one, from the same app checkout, and ducktape-sealed, a person's encrypted conversations and folders from a terminal, from the programs checkout, their paths neutral (ops/neutral-paths.sh) and checked in each binary. `founds <out>` founds a network with the node, the programs and the ducktape-found this release built and fails when the founding does not finish. `cost <out>` measures what that same release spends while nobody uses it (ops/cost.py) and adds it, with what that network spent on its programs by what its node told (ops/used.py), to the releases measured before, and fails where a kind of run or query that matters cost twice its cheapest on both of the last two days that are over. `source <out>` makes a copy of core's and app's `main` as this release has them and of programs at the pack's commit, each under the name `main`, in the files git reads from any static server. Whatever is made of programs is made at the commit `ran` left, the one in the release's pack, which `main` or a branch `stable/*` of programs holds.
# The release workflows run each in a check of its own; ops/README.md § A ducktape release says where the outputs are published. In such a run (TREE) what a build writes stays, so that the computer counts it before it removes it, and the cargo home passes on only the git checkouts this release built from, since no built unit that outlives the run names them.
set -euo pipefail
what=${1:?core-<platform>, web, codes, founding, programs, founds, cost, source, or the target triple to build for}
out=${2:?the folder the check keeps}
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
mkdir -p "$out"
PATH="$PATH:${CARGO_HOME:-$HOME/.cargo}/bin"
export PATH
scratch=$(mktemp -d "${TMPDIR:-/tmp}/release-ducktape.XXXXXX")
if [[ -n "${TREE:-}" ]]; then
  rm -rf "${CARGO_HOME:-$TREE/cache/cargo}/git/checkouts"
else
  trap 'rm -rf "$scratch"' EXIT
fi
export CARGO_TARGET_DIR="$scratch/target" ZIG_GLOBAL_CACHE_DIR="$scratch/zig"
digest() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

if [[ "$what" == core-* ]]; then
  "$repo/ops/build-core.sh" "$out" "${what#core-}"
  exit 0
fi

offered="${NEEDS:?the outputs of the ran job}/ran/release.json"

if [[ "$what" == codes ]]; then
  if [[ -f "$offered" ]]; then exit 0; fi
  python3 "${CARRIED:?the script that fetches the codes a list names}" carried "${CODES:?the list of the codes the recommended network released}" "$scratch/codes"
  tar -C "$scratch" -czf "$out/codes.tar.gz" codes
  exit 0
fi

held_by_main_or_a_stable_branch() {
  local programs=$1 commit=$2
  if git -C "$programs" merge-base --is-ancestor "$commit" HEAD; then return; fi
  git -C "$programs" fetch -q --no-tags origin '+refs/heads/stable/*:refs/stable/*'
  [[ -n "$(git -C "$programs" for-each-ref --contains "$commit" refs/stable)" ]]
}

programs_of_this_release() {
  local programs="${WORK:?the workflow inputs}/programs" commit
  commit=$(cat "$NEEDS/ran/programs.commit")
  if [[ "$(git -C "$programs" rev-parse --is-shallow-repository)" == true ]]; then
    git -C "$programs" fetch -q --no-tags --unshallow origin "$(git -C "$programs" rev-parse HEAD)"
  fi
  if ! held_by_main_or_a_stable_branch "$programs" "$commit"; then
    echo "this release founds with programs $commit, which neither main nor a branch stable/* of programs holds" >&2
    exit 1
  fi
  git -C "$programs" checkout -q --detach "$commit"
}

if [[ "$what" == founding ]]; then
  if [[ -f "$offered" ]]; then exit 0; fi
  programs_of_this_release
  : "${ANCHORS:?the file naming the networks this pack recommends}"
  tar -xzf "${NEEDS:?the output of the codes job}/codes/codes.tar.gz" -C "$scratch"
  make -C "${WORK:?the workflow inputs}/programs" -j"$(nproc)" RELEASED="$scratch/codes" wasm-founding
  cp "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/founding.tar.gz" "$out/"
  exit 0
fi

# The coordinators a network founded from the pack starts with stand in release.json as well, for a computer that waits to be set up before it has a pack.
names_coordinators() {
  python3 - "$out/release.json" "${COORDINATORS:?the file listing the coordinators a network founded from this pack starts with}" <<'PY'
import json, pathlib, sys
written, listed = map(pathlib.Path, sys.argv[1:])
record = json.loads(written.read_text()) | {"coordinators": listed.read_text()}
written.write_text(json.dumps(record, ensure_ascii=False) + "\n")
PY
}

if [[ "$what" == programs ]]; then
  core=$(git -C "$repo" rev-parse HEAD)
  core_time=$(git -C "$repo" show -s --format=%ct HEAD)
  if [[ -f "$offered" ]]; then
    "$repo/ops/next.py" beside "${DUCKTAPE_PUBLISHED:?the channel ran read}" "$offered" "$core" "$core_time" "$out"
    names_coordinators
    exit 0
  fi
  programs_of_this_release
  programs="${WORK:?the workflow inputs}/programs"
  needs=${NEEDS:?the outputs of the founding and web jobs}
  recommends=$(dirname "${ANCHORS:?the file naming the networks this pack recommends}")
  released=$(dirname "${CODES:?the list of the codes the recommended network released}")
  founding="$scratch/founding"
  web_sha=$(cat "$needs/web/web.sha256")
  tar -xzf "$needs/founding/founding.tar.gz" -C "$scratch"
  cp "${COORDINATORS:?the file listing the coordinators a network founded from this pack starts with}" "$founding/coordinators.toml"
  "$programs/tools/release-pack.sh" "$out" "$founding" "$needs/web/web-$web_sha.tar.zst"
  anchors=$(git -C "$recommends" rev-parse HEAD)
  anchors_time=$(git -C "$recommends" show -s --format=%ct HEAD)
  codes=$(git -C "$released" rev-parse HEAD)
  codes_time=$(git -C "$released" show -s --format=%ct HEAD)
  page=$(cat "$needs/web/app.commit")
  page_time=$(cat "$needs/web/app.time")
  python3 - "$out/release.json" "$core" "$core_time" "$anchors" "$anchors_time" "$codes" "$codes_time" "$page" "$page_time" <<'PY'
import json, sys
written, core, core_time, anchors, anchors_time = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], int(sys.argv[5])
codes, codes_time, page, page_time = sys.argv[6], int(sys.argv[7]), sys.argv[8], int(sys.argv[9])
packed = json.load(open(written))
record = {"commit": core, "time": core_time, **packed, "anchors": anchors, "anchors_time": anchors_time, "codes": codes, "codes_time": codes_time, "page": page, "page_time": page_time}
open(written, "w").write(json.dumps(record) + "\n")
PY
  names_coordinators
  exit 0
fi

if [[ "$what" == source ]]; then
  programs_of_this_release
  for name in core programs app; do
    checkout=$repo
    if [[ "$name" != core ]]; then checkout="${WORK:?the workflow inputs}/$name"; fi
    copy="$scratch/$name"
    git init -q --bare "$copy"
    git -C "$copy" symbolic-ref HEAD refs/heads/main
    git -C "$copy" fetch -q --no-tags "$(git -C "$checkout" remote get-url origin)" "$(git -C "$checkout" rev-parse HEAD):refs/heads/main"
    git -C "$copy" repack -adfq --window=50
    git -C "$copy" update-server-info
    mkdir -p "$out/$name/info" "$out/$name/objects/info" "$out/$name/objects/pack"
    for served in HEAD info/refs objects/info/packs; do cp "$copy/$served" "$out/$name/$served"; done
    cp "$copy"/objects/pack/pack-*.{pack,idx} "$out/$name/objects/pack/"
  done
  exit 0
fi

release_into() {
  local into=$1 needs=${NEEDS:?the outputs of the programs and linux-x86_64 jobs}
  shift
  for binary in "$@"; do
    install -m 755 "$needs/linux-x86_64/$binary-linux-x86_64" "$into/$binary"
  done
  mkdir "$into/programs"
  zstd -q -dc < "$(echo "$needs"/programs/programs-*.tar.zst)" | tar -xf - -C "$into/programs"
}

if [[ "$what" == cost ]]; then
  release="$scratch/release"
  mkdir "$release"
  release_into "$release" ducktape halo ducktape-found
  "$repo/ops/earlier-costs.py" "$release/ducktape" "${DUCKTAPE_NODE:?the node this run reaches}" \
    --ci "${COSTS_CI:?the program whose checks measured the releases before}" \
    --files "${COSTS_FILES:?the program that holds what those checks kept}" \
    --repo "${COSTS_REPO:?the repository they are checks of}" \
    --dispatch "${COSTS_DISPATCH:?the event type a release is dispatched as}" > "$scratch/costs.json"
  cp "$scratch/costs.json" "$out/costs.json"
  taskset -c 0-3 "$repo/ops/cost.py" "$release" --releases "$out/costs.json"
  "$repo/ops/used.py" added "$NEEDS/told/told.json" "$out/costs.json"
  exit 0
fi

if [[ "$what" == founds ]]; then
  release_into "$scratch" ducktape ducktape-found
  node=("$scratch/ducktape" --workspace "$scratch/node")
  address=$("${node[@]}" start | python3 -c 'import json, sys; print(json.load(sys.stdin)["address"])')
  found=("$scratch/ducktape-found" --node "$address" --workspace "$scratch/account" --code-file "$scratch/node/setup-code")
  export DUCKTAPE_PASSWORD=the-check-throws-this-away
  ended=0
  "$repo/ops/founding.py" check "${found[@]}" || ended=$?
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
  "$app/web/ops/build.sh" "$scratch/page"
  "$app/web/ops/pack.sh" "$scratch/page" "$out/web.tar.zst"
  dated=$(git -C "$app" show -s --format=%ct HEAD)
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
published=${DUCKTAPE_PUBLISHED:?the release channel the node founds from}
commit=$(git -C "$repo" rev-parse HEAD)
DUCKTAPE_COMMIT_TIME=$(git -C "$repo" show -s --format=%ct HEAD)
export DUCKTAPE_COMMIT="$commit" DUCKTAPE_COMMIT_TIME
programs_of_this_release
programs=$WORK/programs
export NEUTRAL_PATHS_ALSO="$app=/app $programs=/programs"
"$repo/ops/build-core.sh" "$out" "$platform"
source "$repo/ops/neutral-paths.sh"
if [[ "$what" == *-linux-gnu ]]; then
  source "$repo/ops/linux-compilers.sh" "$what"
fi
(cd "$app" && cargo build --locked --release -p ducktape-found --target "$what")
found=ducktape-found-$platform
cp "$CARGO_TARGET_DIR/$what/release/ducktape-found" "$out/$found"
neutral_paths_check "$out/$found"
# it draws with the faces it brings and asks no computer for its own, whose library is therefore looked for as it runs and not here
(cd "$app" && RUST_FONTCONFIG_DLOPEN=1 cargo build --locked --release -p ducktape-screens --target "$what")
screens=ducktape-screens-$platform
cp "$CARGO_TARGET_DIR/$what/release/ducktape-screens" "$out/$screens"
neutral_paths_check "$out/$screens"
(cd "$repo" && cargo build --locked --release -p git-remote-duck --target "$what")
remote=git-remote-duck-$platform
cp "$CARGO_TARGET_DIR/$what/release/git-remote-duck" "$out/$remote"
neutral_paths_check "$out/$remote"
(cd "$programs" && cargo build --locked --profile command -p ducktape-sealed --target "$what")
sealed=ducktape-sealed-$platform
cp "$CARGO_TARGET_DIR/$what/command/ducktape-sealed" "$out/$sealed"
neutral_paths_check "$out/$sealed"
for binary in ducktape halo ducktape-found ducktape-screens git-remote-duck ducktape-sealed; do
  name=$binary-$platform
  (cd "$out" && digest "$name" > "$name.sha256")
done
echo "ducktape-$platform, halo-$platform and git-remote-duck-$platform of core $commit, $found and $screens of app $app_commit and $sealed of programs $(git -C "$programs" rev-parse HEAD), founding from $published/release.json"
