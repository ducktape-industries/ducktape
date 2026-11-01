#!/usr/bin/env bash
# Builds a Ducktape OS image without root: `ops/os/build.sh <out> <state size>` writes <out>/ducktape-os.raw, a UEFI GPT disk of an ESP holding one UKI (Ubuntu's kernel and an
# initramfs of ducktape-init), ducktape-system (a squashfs root: this tree's `ducktape`, udev, the kernel's modules, cage and the ducktape app) and ducktape-state (ext4, <state size>).
set -euo pipefail
out=${1:?the folder the image is written to}
state_size=${2:?the state partition size, as truncate reads it, like 1G}
export PATH=$PATH:/usr/sbin:/sbin
app_published=${APP_PUBLISHED:-https://dl.ducktape.industries/app}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(cd "$here/../.." && pwd -P)
. "$here/packages.sh"
mkdir -p "$out"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export PACKAGES_RECORD=$out/packages
: > "$PACKAGES_RECORD"
packages_index "$work"

kernel=$(package_field linux-image-generic Depends | sed 's/,.*//; s/ .*//; s/^linux-image-//')
packages_add "$work/kernel" "linux-image-unsigned-$kernel"
packages_add "$work/stub" systemd-boot-efi
packages_add "$work/mtools" mtools
stub=$work/stub/usr/lib/systemd/boot/efi/linuxx64.efi.stub

cd "$repo"
commit=$(git rev-parse HEAD)
targets=${CARGO_TARGET_DIR:-$repo/target}
RUSTFLAGS="-C target-feature=+crt-static" \
  cargo build --locked --release -p ducktape-init --target x86_64-unknown-linux-gnu
cargo build --locked --release -p node-bin

app_sha=${APP_SHA:-$(curl -fsS "$app_published/stable.json" |
  python3 -c 'import json, sys; print(json.loads(json.load(sys.stdin)["manifest"])["artifacts"]["linux-x86_64"]["sha256"])')}
curl -fsSL "$app_published/Ducktape-$app_sha-linux-x86_64.tar.gz" -o "$work/app.tar.gz"
echo "$app_sha  $work/app.tar.gz" | sha256sum --check --quiet --strict -

root=$work/root
mkdir -p "$root/usr"/{bin,sbin,lib,lib64}
for merged in bin sbin lib lib64; do ln -s "usr/$merged" "$root/$merged"; done
mkdir -p "$root"/{dev,proc,sys,run,tmp,state,etc/ssl/certs,opt/ducktape}
packages_install "$root" udev cage libgl1-mesa-dri libwayland-egl1 libwayland-cursor0 dmz-cursor-theme fonts-dejavu-core
packages_add "$root" "linux-modules-$kernel"
depmod -b "$root" "$kernel"
install -m 0755 "$targets/release/ducktape" "$root/usr/bin/ducktape"
strip "$root/usr/bin/ducktape"
tar -xzf "$work/app.tar.gz" -C "$root/opt/ducktape" --no-same-owner
PACKAGES_SEARCH=opt/ducktape packages_complete "$root" "$root/usr/bin/ducktape" "$root/usr/bin/cage" \
  "$root/opt/ducktape/ducktape-app" "$root"/opt/ducktape/*.so*
cp /etc/ssl/certs/ca-certificates.crt "$root/etc/ssl/certs/"
ln -sf ../run/resolv.conf "$root/etc/resolv.conf"
printf 'root:x:0:0:root:/state/home:/usr/sbin/nologin\n' > "$root/etc/passwd"
printf 'root:x:0:\n' > "$root/etc/group"
rm -rf "$root/etc/os-release" "$root/usr/lib/os-release"
cat > "$root/etc/os-release" <<EOF
NAME="Ducktape OS"
ID=ducktape
VERSION_ID=$commit
PRETTY_NAME="Ducktape OS ($commit)"
EOF
rm -rf "$root/usr/share"/{doc,man,info,lintian,locale}
mksquashfs "$root" "$work/system.img" -comp zstd -all-root -noappend -quiet -no-progress

initramfs=$work/initramfs
mkdir -p "$initramfs"/{dev,proc,sys,run,sysroot}
install -m 0755 "$targets/x86_64-unknown-linux-gnu/release/ducktape-init" "$initramfs/init"
strip "$initramfs/init"
device_nodes() {
  local inode=1
  entry() {
    local namesize=$(( ${#1} + 1 ))
    printf '070701%08X%08X%08X%08X%08X%08X%08X%08X%08X%08X%08X%08X%08X' \
      "$inode" "$2" 0 0 1 0 0 0 0 "$3" "$4" "$namesize" 0
    printf '%s\0' "$1"
    head -c $(( (4 - (110 + namesize) % 4) % 4 )) /dev/zero
    inode=$(( inode + 1 ))
  }
  entry dev $(( 8#040755 )) 0 0
  entry dev/console $(( 8#020600 )) 5 1
  entry dev/null $(( 8#020666 )) 1 3
  entry 'TRAILER!!!' 0 0 0
}
device_nodes > "$work/devices.cpio"
(cd "$initramfs" && find . -mindepth 1 | LC_ALL=C sort | cpio --quiet -o -H newc -R 0:0 --reproducible) > "$work/initramfs.cpio"
cat "$work/devices.cpio" "$work/initramfs.cpio" | zstd -q -19 -T0 > "$work/initrd"

printf 'console=tty0 console=ttyS0 panic=-1' > "$work/cmdline"
align=$(( 16#$(objdump -p "$stub" | awk '$1 == "SectionAlignment" { print $2 }') ))
read -r last_size last_vma < <(objdump -h "$stub" | awk 'NF == 7 && $1 ~ /^[0-9]+$/ { size = $3; vma = $4 } END { print size, vma }')
next=$(( 16#$last_size + 16#$last_vma ))
sections=()
for section in osrel:"$root/etc/os-release" cmdline:"$work/cmdline" initrd:"$work/initrd" linux:"$work/kernel/boot/vmlinuz-$kernel"; do
  name=${section%%:*}
  file=${section#*:}
  next=$(( (next + align - 1) / align * align ))
  sections+=(--add-section ".$name=$file" --change-section-vma ".$name=$(printf '0x%x' "$next")")
  next=$(( next + $(stat -c %s "$file") ))
done
objcopy "${sections[@]}" "$stub" "$work/ducktape.efi"

mebibyte=1048576
mebibytes() { echo $(( ($(stat -c %s "$1") + mebibyte - 1) / mebibyte )); }
esp_mib=$(( 2 * $(mebibytes "$work/ducktape.efi") + 1 ))
truncate -s "${esp_mib}M" "$work/esp.img"
mkfs.vfat -n DUCKTAPE "$work/esp.img" > /dev/null
export MTOOLS_SKIP_CHECK=1
"$work/mtools/usr/bin/mmd" -i "$work/esp.img" ::/EFI ::/EFI/BOOT
"$work/mtools/usr/bin/mcopy" -i "$work/esp.img" "$work/ducktape.efi" ::/EFI/BOOT/BOOTX64.EFI
system_mib=$(mebibytes "$work/system.img")
truncate -s "${system_mib}M" "$work/system.img"

truncate -s "$state_size" "$work/state.img"
mkfs.ext4 -q -F -L ducktape-state -E root_owner=0:0 "$work/state.img"

sector=512
first=2048
backup_gpt=33
esp_sectors=$(( esp_mib * mebibyte / sector ))
system_sectors=$(( system_mib * mebibyte / sector ))
state_sectors=$(( $(stat -c %s "$work/state.img") / sector ))
system_start=$(( first + esp_sectors ))
state_start=$(( system_start + system_sectors ))
image=$out/ducktape-os.raw
rm -f "$image"
truncate -s $(( (state_start + state_sectors + backup_gpt) * sector )) "$image"
sfdisk --quiet "$image" <<EOF
label: gpt
start=$first, size=$esp_sectors, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name="EFI system"
start=$system_start, size=$system_sectors, type=4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709, name="ducktape-system"
start=$state_start, size=$state_sectors, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name="ducktape-state"
EOF
for part in esp:$first system:$system_start state:$state_start; do
  dd if="$work/${part%%:*}.img" of="$image" bs=1M seek=$(( ${part#*:} * sector )) oflag=seek_bytes conv=notrunc,sparse status=none
done

gpu=$(find "$root/usr/lib/modules/$kernel" -name 'virtio-gpu.ko*' -printf '%f' -quit)
printf 'core %s\nkernel %s\napp %s\nuki %s bytes\ninitrd %s bytes\nesp %s MiB\nsystem %s MiB\nstate %s\nvirtio-gpu module %s\n' \
  "$commit" "$kernel" "$app_sha" "$(stat -c %s "$work/ducktape.efi")" "$(stat -c %s "$work/initrd")" \
  "$esp_mib" "$system_mib" "$state_size" "${gpu:-missing}" > "$out/manifest"
echo "$image from core $commit, kernel $kernel, app $app_sha"
