#!/usr/bin/env bash
# Build Kiln.app for one architecture, then the DMG people download and the
# zipped bundle the app updates from.
#
#   packaging/macos/bundle.sh <version> <aarch64|x86_64>
#
# Signs with APPLE_SIGNING_IDENTITY when set and notarizes when APPLE_ID,
# APPLE_TEAM_ID and APPLE_APP_PASSWORD are set too; otherwise signs ad hoc.
set -euo pipefail

version=$1
arch=$2
target=$arch-apple-darwin
root=$(cd "$(dirname "$0")/../.." && pwd)
out=$root/dist
app=$out/macos-$arch/Kiln.app
name=Kiln-$version-macos-$arch

KILN_RELEASE=1 cargo build --release --locked -p kiln-app --target "$target"

rm -rf "$out/macos-$arch"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$root/target/$target/release/kiln" "$app/Contents/MacOS/kiln"
cp "$root/packaging/icons/kiln.icns" "$app/Contents/Resources/kiln.icns"
# macOS wants three plain numbers, so a release candidate's suffix is dropped.
sed "s/@VERSION@/${version%%-*}/g" "$root/packaging/macos/Info.plist" > "$app/Contents/Info.plist"

if [[ -n ${APPLE_SIGNING_IDENTITY:-} ]]; then
  codesign --force --options runtime --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$app"
else
  echo "warning: APPLE_SIGNING_IDENTITY is unset; signing ad hoc" >&2
  codesign --force --sign - "$app"
fi

notarizing=
[[ -n ${APPLE_SIGNING_IDENTITY:-} && -n ${APPLE_ID:-} ]] && notarizing=1
notarize() {
  xcrun notarytool submit "$1" --wait \
    --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD"
}

# The update zip. Stapling the bundle lets its ticket travel inside the zip.
ditto -c -k --keepParent "$app" "$out/$name.app.zip"
if [[ -n $notarizing ]]; then
  notarize "$out/$name.app.zip"
  xcrun stapler staple "$app"
  ditto -c -k --keepParent "$app" "$out/$name.app.zip"
fi

stage=$out/macos-$arch/dmg
mkdir -p "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
hdiutil create -quiet -volname Kiln -srcfolder "$stage" -format UDZO -ov "$out/$name.dmg"
if [[ -n ${APPLE_SIGNING_IDENTITY:-} ]]; then
  codesign --force --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$out/$name.dmg"
fi
if [[ -n $notarizing ]]; then
  notarize "$out/$name.dmg"
  xcrun stapler staple "$out/$name.dmg"
fi
rm -rf "$stage"
