#!/bin/bash
# Rebuilds boot.img and core.img (GRUB for legacy BIOS boot) from Ubuntu's
# GRUB packages. Run on Linux (or WSL) from this directory. Nothing is installed.
#
# boot.img goes into the MBR, core.img into the gap before the first partition.
# core.img's embedded config finds /bootmgr on the drive and chain-loads it.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
cd "$work"
apt-get download grub-pc-bin grub2-common
for f in *.deb; do dpkg-deb -x "$f" root; done
mods="$work/root/usr/lib/grub/i386-pc"
"$work/root/usr/bin/grub-mkimage" -O i386-pc -d "$mods" -o "$here/core.img" \
  -c "$here/embed.cfg" -p /boot/grub \
  biosdisk part_msdos fat exfat search search_fs_file ntldr boot echo
cp "$mods/boot.img" "$here/boot.img"
dpkg-deb -f grub-pc-bin_*.deb Version > "$here/VERSION"
rm -rf "$work"
echo "built with GRUB $(cat "$here/VERSION")"
