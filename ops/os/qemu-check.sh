#!/usr/bin/env bash
# Boots a Ducktape OS image in QEMU (TCG, OVMF) without root: `ops/os/qemu-check.sh <image> <out>` passes when boot 1 (server) stands by with a new node key and powers off on
# Ctrl-Alt-Del, boot 2 (desktop) stands by with the same key and the app on its session logging, shown in <out>/desktop.png, and boot 3 (node.toml written) runs the node and stops it, each on Ctrl-Alt-Del.
set -euo pipefail
image=${1:?the raw disk image ops/os/build.sh wrote}
out=${2:?the folder the boots are recorded in}
boot_bound=${BOOT_BOUND:-1200}
app_drawing='Selected GPU adapter'
shot_spacing=5
export PATH=$PATH:/usr/sbin:/sbin
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
. "$here/packages.sh"
mkdir -p "$out"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export PACKAGES_RECORD=$out/qemu-packages
: > "$PACKAGES_RECORD"
packages_index "$work"

qemu_root=$work/qemu
packages_add "$qemu_root" qemu-system-x86 qemu-system-common ovmf
qemu=$qemu_root/usr/bin/qemu-system-x86_64
export LD_LIBRARY_PATH=$qemu_root/usr/lib/x86_64-linux-gnu:$qemu_root/lib/x86_64-linux-gnu
export QEMU_MODULE_DIR=$qemu_root/usr/lib/x86_64-linux-gnu/qemu
tcg=$QEMU_MODULE_DIR/accel-tcg-x86_64.so
before=''
while missing=$(ldd "$qemu" "$tcg" | awk '$3 == "not" { print $1 }' | sort -u); [[ -n $missing ]]; do
  if [[ $missing == "$before" ]]; then
    echo "qemu still lacks" $missing >&2
    exit 1
  fi
  before=$missing
  for soname in $missing; do packages_add "$qemu_root" "$(library_package "$soname")"; done
done
firmware=$qemu_root/usr/share/OVMF
disk=$work/disk.raw
cp --sparse=always "$image" "$disk"

with_state() {
  local start size status=0
  read -r start size < <(sfdisk --dump "$disk" | awk -F'[=,]' '/name="ducktape-state"/ { print $2 + 0, $4 + 0 }')
  dd if="$disk" of="$work/state.img" bs=1M skip=$(( start * 512 )) count=$(( size * 512 )) iflag=skip_bytes,count_bytes status=none
  if dumpe2fs -h "$work/state.img" 2> /dev/null | grep -q needs_recovery; then
    echo "the state partition was not left clean" >&2
    return 1
  fi
  "$@" "$work/state.img" || status=$?
  dd if="$work/state.img" of="$disk" bs=1M seek=$(( start * 512 )) oflag=seek_bytes conv=notrunc status=none
  rm -f "$work/state.img"
  return "$status"
}

write_state() {
  local path=$1 content=$2
  printf '%s' "$content" > "$work/content"
  printf 'cd %s\nrm %s\nwrite %s %s\n' "$(dirname "$path")" "$(basename "$path")" "$work/content" "$(basename "$path")" > "$work/commands"
  with_state debugfs -w -f "$work/commands" > /dev/null 2>&1
}

remove_state() {
  printf 'rm %s\n' "$1" > "$work/commands"
  with_state debugfs -w -f "$work/commands" > /dev/null 2>&1
}

reached() {
  case $1 in
    standby) [[ -n $key && -n $network && -n $standby ]] ;;
    desktop) [[ -n $key && -n $network && -n $standby && -n $session && -n $app ]] ;;
    node) [[ -n $key && -n $network && -n $node ]] ;;
  esac
}

shoot_then_stop() {
  local monitor=$1 shot=$work/shot.png blank='' attempt
  for (( attempt = 0; attempt * shot_spacing < boot_bound; attempt++ )); do
    rm -f "$shot"
    printf 'screendump %s -f png\n' "$shot" >&"$monitor"
    sleep "$shot_spacing"
    if [[ ! -s $shot ]]; then continue; fi
    if [[ -z $blank ]]; then blank=$(cksum < "$shot"); continue; fi
    if [[ $(cksum < "$shot") != "$blank" ]]; then cp "$shot" "$out/desktop.png"; break; fi
  done
  printf 'sendkey ctrl-alt-delete\n' >&"$monitor"
}

boot() {
  local number=$1 wants=$2 log=$out/boot-$1.log monitor=$work/monitor-$1 line running drain console to_monitor asked=''
  local devices=()
  if [[ $wants == desktop ]]; then devices=(-device virtio-gpu-pci,romfile= -device virtio-keyboard-pci -device virtio-tablet-pci); fi
  : > "$log"
  key='' origin='' network='' standby='' session='' app='' node='' off=''
  mkfifo "$monitor.in" "$monitor.out"
  cp "$firmware/OVMF_VARS_4M.fd" "$work/vars-$number.fd"
  exec {to_monitor}<>"$monitor.in"
  exec {console}< <(exec timeout "$boot_bound" "$qemu" -machine q35 -accel tcg -cpu max -smp 4 -m 4096 \
    -nodefaults -no-reboot -display none -serial stdio -monitor "pipe:$monitor" "${devices[@]}" \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$firmware/OVMF_CODE_4M.fd" \
    -drive "if=pflash,format=raw,unit=1,file=$work/vars-$number.fd" \
    -drive "if=virtio,format=raw,file=$disk" \
    -netdev user,id=net0 -device virtio-net-pci,netdev=net0,romfile= \
    -device virtio-rng-pci < /dev/null 2>&1)
  running=$!
  cat < "$monitor.out" > "$out/monitor-$number.log" &
  drain=$!
  while IFS= read -r line <&"$console"; do
    line=${line%$'\r'}
    printf '%s\n' "$line" >> "$log"
    case $line in
      *"ducktape-init: node key "*) read -r key origin <<< "${line#*node key }" ;;
      *"ducktape-init: network "*) network=${line#*ducktape-init: } ;;
      *"ducktape-init: standby"*) standby=yes ;;
      *"ducktape-init: desktop session running"*) session=yes ;;
      *"ducktape-init: node running"*) node=yes ;;
      *"ducktape-init: powering off"*) off=yes ;;
      *"$app_drawing"*) if [[ -n $session && -z $app ]]; then app=$line; fi ;;
      *"ducktape-init: halted"* | *"Kernel panic"*) printf 'quit\n' >&"$to_monitor" ;;
    esac
    if [[ -z $asked ]] && reached "$wants"; then
      asked=yes
      case $wants in
        desktop) shoot_then_stop "$to_monitor" & ;;
        standby | node) printf 'sendkey ctrl-alt-delete\n' >&"$to_monitor" ;;
      esac
    fi
  done
  wait "$running" 2> /dev/null || true
  kill "$drain" 2> /dev/null || true
  exec {console}<&-
  exec {to_monitor}>&-
}

summary() {
  printf 'boot %s (%s s): node key %s %s; %s; standby %s; desktop session %s; node %s; powered off %s\n' \
    "$1" "$2" "${key:-none}" "${origin:-}" "${network:-no network}" "${standby:-no}" "${session:-no}" "${node:-no}" "${off:-no}" >> "$out/result"
  if [[ -n $app ]]; then printf '  app: %s\n' "$app" >> "$out/result"; fi
}

: > "$out/result"
started=$SECONDS
boot 1 standby
summary 1 $(( SECONDS - started ))
first_key=$key
server_stood_by=$([[ $origin == minted && -n $network && -n $standby && -n $off ]] && echo yes || echo no)

write_state /mode desktop
started=$SECONDS
boot 2 desktop
summary 2 $(( SECONDS - started ))
desktop_stood_by=$([[ $origin == kept && $key == "$first_key" && -n $network && -n $standby && -n $session && -n $app && -n $off && -s $out/desktop.png ]] && echo yes || echo no)

remove_state /mode
write_state /ducktape/node.toml ''
started=$SECONDS
boot 3 node
summary 3 $(( SECONDS - started ))
node_ran=$([[ $key == "$first_key" && -n $node && -n $off ]] && echo yes || echo no)

printf 'server standby %s; desktop standby %s; node run and stop %s\n' "$server_stood_by" "$desktop_stood_by" "$node_ran" >> "$out/result"
if [[ $server_stood_by == yes && $desktop_stood_by == yes && $node_ran == yes ]]; then
  echo passed >> "$out/result"
  exit 0
fi
echo failed >> "$out/result"
exit 1
