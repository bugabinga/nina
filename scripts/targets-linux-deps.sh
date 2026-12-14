#!/usr/bin/env bash
set -euo pipefail

# Ubuntu runner only. Keep the system package database and APT hooks untouched.
prefix="$RUNNER_TEMP/nina-linux-deps"
mkdir -p "$prefix"/{lists/partial,cache,conf.d,debs,sysroot}
export APT_CONFIG="$prefix/apt.conf"
{
  printf 'Dir::Etc::parts "%s/conf.d";\nDir::Etc::main "/dev/null";\n' "$prefix"
  printf 'Dir::State::lists "%s/lists";\nDir::Cache "%s/cache";\n' "$prefix" "$prefix"
  printf 'APT::Sandbox::User "%s";\n' "$(id -un)"
} > "$APT_CONFIG"
apt-get update
cd "$prefix/debs"
apt-get download libfontconfig-dev libfontconfig1 libfreetype-dev libfreetype6 \
  libxkbcommon-dev libxkbcommon0 libxkbcommon-x11-dev libxkbcommon-x11-0 \
  libxcb1-dev libxcb1 libxcb-xkb1
for package in ./*.deb; do
  dpkg-deb --extract "$package" "$prefix/sysroot"
done

lib="$prefix/sysroot/usr/lib/x86_64-linux-gnu"
# Relocate the dev packages' own .pc files without redirecting system dependencies.
for pc in "$lib"/pkgconfig/*.pc; do
  sed -i "s|^prefix=/usr\$|prefix=$prefix/sysroot/usr|" "$pc"
done
{
  printf 'PKG_CONFIG_PATH=%s/pkgconfig\n' "$lib"
  printf 'LIBRARY_PATH=%s\n' "$lib"
  printf 'LD_LIBRARY_PATH=%s\n' "$lib"
} >> "$GITHUB_ENV"
