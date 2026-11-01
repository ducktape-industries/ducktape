# Ubuntu noble's packages for the Ducktape OS scripts, without root. `packages_index DIR` reads the archive's package and library indexes into DIR; `packages_add ROOT NAME...`
# unpacks exactly those packages into ROOT, `packages_install ROOT NAME...` them and all they depend on, and `packages_complete ROOT FILE...` the packages of every library FILEs need that ROOT lacks.
UBUNTU_MIRROR=${UBUNTU_MIRROR:-https://archive.ubuntu.com/ubuntu}
UBUNTU_SUITE=noble
LIBRARY_DIRS=(usr/lib/x86_64-linux-gnu usr/lib lib/x86_64-linux-gnu lib)
declare -A PACKAGES_UNPACKED=()

packages_index() {
  PACKAGES_DIR=$1
  local pocket component
  : > "$PACKAGES_DIR/Packages"
  : > "$PACKAGES_DIR/Libraries"
  for pocket in "$UBUNTU_SUITE-updates" "$UBUNTU_SUITE"; do
    for component in main universe; do
      curl -fsSL "$UBUNTU_MIRROR/dists/$pocket/$component/binary-amd64/Packages.xz" | xz -d >> "$PACKAGES_DIR/Packages"
    done
    curl -fsSL "$UBUNTU_MIRROR/dists/$pocket/Contents-amd64.gz" | gzip -d |
      awk '$1 ~ /^(usr\/)?lib\/x86_64-linux-gnu\/[^\/]+\.so/' >> "$PACKAGES_DIR/Libraries"
  done
}

package_field() {
  awk -v want="$1" -v key="$2:" '
    $1 == "Package:" { hit = ($2 == want) }
    hit && $1 == key { sub(/^[^ ]+ /, ""); print; exit }
  ' "$PACKAGES_DIR/Packages"
}

library_package() {
  awk -v soname="$1" '
    { count = split($1, parts, "/") }
    parts[count] == soname { split($NF, owners, ","); count = split(owners[1], where, "/"); print where[count]; found = 1; exit }
    END { exit !found }
  ' "$PACKAGES_DIR/Libraries" || { echo "no package holds $1" >&2; return 1; }
}

package_closure() {
  awk -v wanted="$*" -v skipped="${PACKAGES_SKIPPED:-}" '
    function bare(name) { sub(/\(.*\)/, "", name); sub(/:[a-z0-9]+/, "", name); gsub(/[ \t]/, "", name); return name }
    function resolve(group,   options, count, i, want) {
      count = split(group, options, "|")
      for (i = 1; i <= count; i++) {
        want = bare(options[i])
        if (want in depends) return want
        if (want in provider) return provider[want]
      }
      return ""
    }
    $1 == "Package:" { name = $2; known = (name in depends); if (!known) depends[name] = ""; next }
    known { next }
    $1 == "Depends:" || $1 == "Pre-Depends:" { line = $0; sub(/^[^ ]+ /, "", line); depends[name] = depends[name] "," line; next }
    $1 == "Provides:" {
      line = $0; sub(/^[^ ]+ /, "", line); count = split(line, provided, ",")
      for (i = 1; i <= count; i++) { virtual = bare(provided[i]); if (!(virtual in provider)) provider[virtual] = name }
    }
    END {
      count = split(skipped, skips, " "); for (i = 1; i <= count; i++) skip[skips[i]] = 1
      asked = split(wanted, names, " "); total = 0
      for (i = 1; i <= asked; i++) {
        real = resolve(names[i])
        if (real == "") { print "no package " names[i] > "/dev/stderr"; failed = 1; continue }
        if (real in chosen) continue
        chosen[real] = 1; queue[++total] = real
      }
      for (head = 1; head <= total; head++) {
        current = queue[head]; print current
        groups = split(depends[current], group, ",")
        for (g = 1; g <= groups; g++) {
          if (group[g] ~ /^[ \t]*$/) continue
          real = resolve(group[g])
          if (real == "") { print "no package gives " group[g] " for " current > "/dev/stderr"; failed = 1; continue }
          if ((real in chosen) || (real in skip)) continue
          chosen[real] = 1; queue[++total] = real
        }
      }
      exit failed
    }
  ' "$PACKAGES_DIR/Packages"
}

package_unpack() {
  local name=$1 root=$2 file sha deb
  if [[ -n ${PACKAGES_UNPACKED["$root $name"]:-} ]]; then return 0; fi
  file=$(package_field "$name" Filename)
  sha=$(package_field "$name" SHA256)
  if [[ -z $file ]]; then
    echo "no package $name in $UBUNTU_SUITE" >&2
    return 1
  fi
  mkdir -p "$PACKAGES_DIR/debs" "$root"
  deb=$PACKAGES_DIR/debs/$name.deb
  if [[ ! -f $deb ]]; then curl -fsSL "$UBUNTU_MIRROR/$file" -o "$deb"; fi
  echo "$sha  $deb" | sha256sum --check --quiet --strict -
  dpkg-deb --fsys-tarfile "$deb" | tar -x -p -C "$root" --keep-directory-symlink --no-same-owner
  PACKAGES_UNPACKED["$root $name"]=1
  printf '%s %s\n' "$name" "$(package_field "$name" Version)" >> "${PACKAGES_RECORD:-/dev/null}"
}

packages_add() {
  local root=$1 name
  shift
  for name; do package_unpack "$name" "$root" || return 1; done
}

packages_install() {
  local root=$1 closure
  shift
  closure=$(package_closure "$@") || return 1
  packages_add "$root" $closure
}

packages_missing() {
  local root=$1 file soname dir found
  shift
  local -A seen=()
  local queue=("$@") search=(${PACKAGES_SEARCH:-} "${LIBRARY_DIRS[@]}")
  while ((${#queue[@]})); do
    file=${queue[0]}
    queue=("${queue[@]:1}")
    for soname in $(objdump -p "$file" 2> /dev/null | awk '$1 == "NEEDED" { print $2 }'); do
      if [[ -n ${seen[$soname]:-} ]]; then continue; fi
      seen[$soname]=1
      found=''
      for dir in "${search[@]}"; do
        if [[ -e $root/$dir/$soname ]]; then found=$root/$dir/$soname; break; fi
      done
      if [[ -n $found ]]; then queue+=("$found"); else echo "$soname"; fi
    done
  done | sort -u
}

packages_complete() {
  local root=$1 missing before='' soname names
  shift
  while missing=$(packages_missing "$root" "$@"); [[ -n $missing ]]; do
    if [[ $missing == "$before" ]]; then
      echo "$root still lacks" $missing >&2
      return 1
    fi
    before=$missing
    names=()
    for soname in $missing; do names+=("$(library_package "$soname")") || return 1; done
    packages_install "$root" "${names[@]}" || return 1
  done
}
