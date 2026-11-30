#!/usr/bin/env bash
# Build Kiln for Linux and package it as an AppImage, a .deb, an .rpm and a
# tarball.
#
#   packaging/linux/package.sh <version>
#
# Needs nfpm and appimagetool on PATH. Builds for the machine's architecture.
set -euo pipefail

version=$1
arch=$(uname -m)
root=$(cd "$(dirname "$0")/../.." && pwd)
out=$root/dist
stage=$out/linux-$arch
cd "$root"

KILN_RELEASE=1 cargo build --release --locked -p kiln-app

rm -rf "$stage"
mkdir -p "$stage"
cp target/release/kiln "$stage/kiln"
strip "$stage/kiln"

# Tarball: unpack anywhere and run ./kiln.
tarball=kiln-$version-linux-$arch
mkdir -p "$stage/$tarball"
cp "$stage/kiln" packaging/linux/kiln.desktop packaging/icons/kiln.png LICENSE "$stage/$tarball/"
tar -C "$stage" -czf "$out/$tarball.tar.gz" "$tarball"

# Debian and RPM packages.
case $arch in
  x86_64) deb_arch=amd64 ;;
  aarch64) deb_arch=arm64 ;;
  *) echo "unsupported architecture $arch" >&2; exit 1 ;;
esac
export VERSION=$version STAGE=$stage
NFPM_ARCH=$deb_arch nfpm package -f packaging/linux/nfpm.yaml -p deb -t "$out/kiln_${version}_${deb_arch}.deb"
NFPM_ARCH=$arch nfpm package -f packaging/linux/nfpm.yaml -p rpm -t "$out/kiln-${version}-1.${arch}.rpm"

# AppImage. Kiln replaces this file itself when it updates.
appdir=$stage/Kiln.AppDir
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/applications" "$appdir/usr/share/icons/hicolor/512x512/apps"
cp "$stage/kiln" "$appdir/usr/bin/kiln"
cp packaging/linux/kiln.desktop "$appdir/kiln.desktop"
cp packaging/linux/kiln.desktop "$appdir/usr/share/applications/kiln.desktop"
cp packaging/icons/kiln.png "$appdir/kiln.png"
cp packaging/icons/kiln.png "$appdir/usr/share/icons/hicolor/512x512/apps/kiln.png"
cat > "$appdir/AppRun" <<'APPRUN'
#!/bin/sh
exec "$(dirname "$(readlink -f "$0")")/usr/bin/kiln" "$@"
APPRUN
chmod +x "$appdir/AppRun"
# Runners may lack FUSE, so appimagetool unpacks itself instead of mounting.
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=$arch appimagetool --no-appstream "$appdir" "$out/Kiln-$version-linux-$arch.AppImage"
