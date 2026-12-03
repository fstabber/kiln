#!/usr/bin/env bash
# Build Kiln for Linux and package it as an AppImage.
#
#   packaging/linux/package.sh <version>
#
# Needs appimagetool on PATH. Builds for the machine's architecture.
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
