# Sourced by each release build of the node before it compiles: rustc and the C compilers write $HOME, the cargo home, this checkout and the cargo target dir as /home, /cargo, /core and /target, and the crates a toolchain holds for every cargo home (CRATES) as /cargo/registry/src,
# so no panic location, backtrace or debug line in a shipped binary names the build machine's paths (a later, more specific prefix wins over $HOME). NEUTRAL_PATHS_ALSO, `<folder>=<name>` words, adds others, for a build of several checkouts.
# `neutral_paths_check <binary>...` fails the build when a binary still holds one of those paths.
neutral_paths_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
neutral_paths_from=()
neutral_paths_map() {
  local physical seen
  mkdir -p "$1"
  physical=$(cd "$1" && pwd -P)
  for seen in "$1" "$physical"; do
    RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--remap-path-prefix=$seen=$2"
    CFLAGS="${CFLAGS:+$CFLAGS }-ffile-prefix-map=$seen=$2"
    CXXFLAGS="${CXXFLAGS:+$CXXFLAGS }-ffile-prefix-map=$seen=$2"
    neutral_paths_from+=("$seen")
    [[ "$physical" != "$1" ]] || break
  done
}
neutral_paths_check() {
  local binary seen held=0
  for binary in "$@"; do
    for seen in "${neutral_paths_from[@]}"; do
      if LC_ALL=C grep -qaF -- "$seen" "$binary"; then
        echo "$binary holds the build machine's path $seen" >&2
        held=1
      fi
    done
  done
  return "$held"
}
if [[ "${HOME:-}" == /?* ]]; then
  neutral_paths_map "$HOME" /home
fi
neutral_paths_map "${CARGO_HOME:-${HOME:-}/.cargo}" /cargo
neutral_paths_map "$neutral_paths_root" /core
neutral_paths_map "${CARGO_TARGET_DIR:-$neutral_paths_root/target}" /target
if [[ -n "${CRATES:-}" ]]; then
  neutral_paths_map "$CRATES" /cargo/registry/src
fi
for neutral_paths_also in ${NEUTRAL_PATHS_ALSO:-}; do
  neutral_paths_map "${neutral_paths_also%=*}" "${neutral_paths_also##*=}"
done
export RUSTFLAGS CFLAGS CXXFLAGS
