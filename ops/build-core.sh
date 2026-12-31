#!/usr/bin/env bash
# The node and halo a network votes on: `ops/build-core.sh <out> [<platform>...]` leaves ducktape-<platform> and halo-<platform> in <out>, for every platform this computer builds unless some are named, and source.json, the newest protocol version they execute and what the build read beside the code (--inputs prints the names).
# One commit and one set of inputs give the same bytes on any computer, so `ducktape core check` runs the voted commit's own copy of this script. The compilers are TOOLCHAIN's, a folder ops/toolchain installed, or without one the same installed into <out>, each with the variables its env file names, which a caller that brings the toolchain may have set already; Apple's clang, linker and SDK are the Mac's own, so where DUCKTAPE_APPLE_TOOLS names others nothing is built, and that linker writes no debug map (-S): it names each object by the folder it was built in, and the binary's LC_UUID is taken over it, so it would differ from folder to folder even with the map stripped afterwards.
set -euo pipefail
if [[ "${1:-}" == --inputs ]]; then
  printf '%s\n' DUCKTAPE_PUBLISHED DUCKTAPE_APPLE_TOOLS
  exit 0
fi
out=${1:?the folder the binaries are left in}
shift
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
mkdir -p "$out"
out=$(cd "$out" && pwd -P)
unset RUSTFLAGS CFLAGS CXXFLAGS MACOSX_DEPLOYMENT_TARGET SDKROOT
computer=$(uname -s)-$(uname -m)
if [[ $# == 0 ]]; then
  case "$computer" in
    Linux-x86_64) set -- linux-x86_64 linux-aarch64 ;;
    Darwin-arm64) set -- macos-aarch64 ;;
    *) echo "ops/toolchain has no compilers for $computer, so nothing is built here" >&2; exit 0 ;;
  esac
fi
apple=
if [[ "$computer" == Darwin-* ]]; then
  apple="$(xcrun clang --version | sed -n 's/.*(\(clang-[^)]*\)).*/\1/p') $(xcrun ld -v 2>&1 | sed -n 's/.*PROJECT:\(ld[^ ]*\).*/\1/p') sdk-$(xcrun --sdk macosx --show-sdk-build-version)"
  if [[ "${DUCKTAPE_APPLE_TOOLS:-$apple}" != "$apple" ]]; then
    echo "this core is built with $DUCKTAPE_APPLE_TOOLS and this Mac has $apple, so nothing is built here" >&2
    exit 0
  fi
  SDKROOT=$(xcrun --sdk macosx --show-sdk-path)
  export SDKROOT
fi
published=${DUCKTAPE_PUBLISHED:?the release channel the node founds from}
export DUCKTAPE_PUBLISHED
export TMPDIR=${TMPDIR:-/tmp}
export CACHE=${CACHE:-$out/cache}
brought=${TOOLCHAIN:-}
if [[ -z "${TOOLCHAIN:-}" ]]; then
  export TOOLCHAIN="$out/toolchain"
  case "$computer" in
    Darwin-*) "$repo/ops/toolchain/install-macos" "$TOOLCHAIN" ;;
    *) "$repo/ops/toolchain/install" "$TOOLCHAIN" ;;
  esac
fi
while IFS= read -r line; do
  name=${line%%=*}
  [[ -n "$brought" && -n "${!name:-}" ]] || eval "export $name=\"${line#*=}\""
done < "$TOOLCHAIN/env"
PATH="$TOOLCHAIN/bin:$PATH:${CARGO_HOME:-$HOME/.cargo}/bin"
DUCKTAPE_COMMIT=$(git -C "$repo" rev-parse HEAD)
DUCKTAPE_COMMIT_TIME=$(git -C "$repo" show -s --format=%ct HEAD)
export PATH DUCKTAPE_COMMIT DUCKTAPE_COMMIT_TIME
cd "$repo"
source "$repo/ops/neutral-paths.sh"
for platform in "$@"; do
  case "$platform" in
    linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    linux-aarch64) target=aarch64-unknown-linux-gnu ;;
    macos-aarch64)
      target=aarch64-apple-darwin
      RUSTFLAGS="$RUSTFLAGS -Clink-arg=-Wl,-S"
      ;;
    *) echo "no core is built for $platform" >&2; exit 1 ;;
  esac
  if [[ "$target" == *-linux-gnu ]]; then
    source "$repo/ops/linux-compilers.sh" "$target"
  fi
  cargo build --locked --release -p node-bin -p halo-bin --target "$target"
  # A cross build takes jemalloc's page size from .cargo/config.toml alone, and a jemalloc that read it under another name would take 4 KiB without a word.
  if [[ "$platform" == linux-aarch64 ]]; then
    grep -qx '#define LG_PAGE 16' "${CARGO_TARGET_DIR:-$repo/target}/$target"/release/build/tikv-jemalloc-sys-*/out/build/include/jemalloc/internal/jemalloc_internal_defs.h ||
      { echo "jemalloc was not built for 64 KiB pages: ducktape-$platform would end at its start on a computer with larger pages than it was built for" >&2; exit 1; }
  fi
  for binary in ducktape halo; do
    cp "${CARGO_TARGET_DIR:-$repo/target}/$target/release/$binary" "$out/$binary-$platform"
    neutral_paths_check "$out/$binary-$platform"
  done
done
executes=$(cargo run --locked --quiet -p abi --example newest_version)
printf '{"executes": %s, "inputs": {"DUCKTAPE_PUBLISHED": "%s"%s}}\n' \
  "$executes" "$published" "${apple:+, \"DUCKTAPE_APPLE_TOOLS\": \"$apple\"}" > "$out/source.json"
