#!/bin/bash
# Makes a disk image, build.noindex/<productName>-<version>.dmg, of the app scripts/package-mac.sh built: the app beside
# a link to /Applications, so it can be dragged across. It is for testing on Macs that trust the local signing identity
# (the one package-mac.sh uses). Another Mac will block it, because it isn't notarized: this is not a release. Run
# scripts/package-mac.sh first. It signs the image with the same identity, without a timestamp, since no network is
# used and nothing leaves the computer. It checks the image and mounts it once to list its contents, then unmounts it.
#   scripts/dmg-mac.sh     → build.noindex/RayDex-<version>.dmg
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

CONF=shell/src-tauri/tauri.conf.json
# The same identity package-mac.sh signs with.
IDENTITY="${DEVELOPER_ID:-${SIGN_ID:-$( [[ -f .sign-id ]] && head -1 .sign-id || echo - )}}"
fail() { echo "dmg-mac: $*" >&2; exit 1; }

# What package-mac.sh takes from tauri.conf.json.
conf() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$CONF" "$1"; }
NAME=$(conf productName)
VERSION=$(conf version)
BUNDLE_ID=$(conf identifier)
APP="build.noindex/$NAME.app"
DMG="build.noindex/$NAME-$VERSION.dmg"

# 1. The built app must exist, carry the bundle identifier from the config, and pass the signature check.
[[ -d $APP ]] || fail "$APP is missing; run scripts/package-mac.sh first"
built_id=$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$APP/Contents/Info.plist")
[[ $built_id == "$BUNDLE_ID" ]] || fail "$APP has the bundle identifier $built_id, the config says $BUNDLE_ID"
codesign --verify --deep --strict --verbose=2 "$APP" || fail "$APP fails codesign --verify --deep --strict"

# 2. Stage the app beside the /Applications link in a temporary folder. The trap removes the folder, and a mount
# left by a failed check, whatever happens.
STAGE=$(mktemp -d "build.noindex/dmg-stage.XXXXXX")
MOUNT=$(mktemp -d "build.noindex/dmg-mount.XXXXXX")
MOUNTED=0
cleanup() {
  if [[ $MOUNTED == 1 ]]; then
    hdiutil detach "$MOUNT" -quiet 2> /dev/null || hdiutil detach "$MOUNT" -force -quiet 2> /dev/null || true
  fi
  rm -rf "$STAGE" "$MOUNT"
}
trap cleanup EXIT
ditto "$APP" "$STAGE/$NAME.app"
ln -s /Applications "$STAGE/Applications"

# 3. Make the image and sign it. No timestamp: codesign would ask a timestamp server for a real identity, and this
# image is for this Mac only.
rm -f "$DMG"
hdiutil create -volname "$NAME" -srcfolder "$STAGE" -fs HFS+ -format ULFO -ov "$DMG"
codesign --force --sign "$IDENTITY" --timestamp=none "$DMG"
echo "Signed $([[ $IDENTITY == - ]] && echo ad hoc || echo "with \"$IDENTITY\"")"

# 4. Checks: the signature, the image's own checksums, and the contents once mounted read-only.
codesign --verify --verbose=2 "$DMG"
hdiutil verify "$DMG"
hdiutil attach -nobrowse -readonly -mountpoint "$MOUNT" "$DMG" > /dev/null
MOUNTED=1
[[ -d $MOUNT/$NAME.app ]] || fail "the image has no $NAME.app"
[[ -L $MOUNT/Applications ]] || fail "the image has no link to /Applications"
ls -1 "$MOUNT"
hdiutil detach "$MOUNT" -quiet
MOUNTED=0

echo "Made $DMG"
du -sh "$DMG"
