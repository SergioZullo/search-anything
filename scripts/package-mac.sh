#!/bin/bash
# Builds "RayDex.app" for the Mac to try: the Tauri shell (shell/) as the app's program, with the Swift engine
# (`digup`) and the Rust engine (`search-anything-engine`) in Contents/MacOS/helper, where the shell looks for them
# (shell/src-tauri/src/options.rs). Both engines are signed first, then the app. The identity is DEVELOPER_ID, else
# SIGN_ID, else the first line of .sign-id (one line, gitignored), else ad hoc. A local identity keeps macOS's privacy
# grants (folders, Full Disk Access) across rebuilds: an ad hoc signature's requirement is its cdhash, and every build
# changes that, so macOS asks again. It builds and checks; it never installs, copies to /Applications, opens the app or
# adds a login item.
#   scripts/package-mac.sh           → build.noindex/RayDex.app   (build.noindex/ is ignored by git)
#   scripts/dmg-mac.sh               then makes a disk image of the built app (build.noindex/RayDex-<version>.dmg)
#   DEVELOPER_ID="Developer ID Application: …" scripts/package-mac.sh     signed with that identity instead
#   JOBS=2 (default)                 compile jobs for cargo and swift
# Needs Swift, Rust, the patched llama.cpp (scripts/build-llama.sh builds it once, into Vendor/) and PDFium
# (scripts/fetch-pdfium.sh fetches the pinned build, which the Rust engine loads to read PDFs when asked to).
#
# The bundle is assembled here rather than by `cargo tauri build`: that command puts extra programs flat in
# Contents/MacOS or in Resources, not in helper/, and needs a tool installed; the plist is a dozen keys from tauri.conf.json.
# The third-party notices (scripts/notices.py mac) go in Resources, where Settings' Licenses link looks.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

if [[ -z "${DEVELOPER_DIR:-}" && -d /Applications/Xcode.app ]]; then
  export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
fi
JOBS="${JOBS:-2}"
CONF=shell/src-tauri/tauri.conf.json
IDENTITY="${DEVELOPER_ID:-${SIGN_ID:-$( [[ -f .sign-id ]] && head -1 .sign-id || echo - )}}"
fail() { echo "package-mac: $*" >&2; exit 1; }

# What the plist takes from tauri.conf.json.
conf() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$CONF" "$1"; }
NAME=$(conf productName)
VERSION=$(conf version)
BUNDLE_ID=$(conf identifier)
APP="build.noindex/$NAME.app"
MACOS="$APP/Contents/MacOS"
HELPER="$MACOS/helper"

# 1. Build. llama.cpp (rebuilt only when its tag or patch changes), then the three programs.
scripts/build-llama.sh
scripts/fetch-pdfium.sh
cargo build --release -j "$JOBS" --manifest-path rust/Cargo.toml -p search-anything-engine --bin search-anything-engine
swift build -c release -j "$JOBS" --product digup
DIGUP="$(swift build -c release --show-bin-path)/digup"
# tauri/custom-protocol: what `tauri build` adds, so the pages are the ones inside the program, not a dev server's.
cargo build --release -j "$JOBS" --manifest-path shell/src-tauri/Cargo.toml --features tauri/custom-protocol
SHELL_BIN=shell/src-tauri/target/release/digup-shell
ENGINE=rust/target/release/search-anything-engine
PDFIUM=Vendor/pdfium/lib/libpdfium.dylib
for file in "$DIGUP" "$ENGINE" "$SHELL_BIN" "$PDFIUM" shell/src-tauri/icons/icon.icns; do
  [[ -f $file ]] || fail "missing $file"
done

# 2. The bundle. The program is named like the app (nothing else in MacOS/ shares its name on a case-insensitive disk).
rm -rf "$APP"
FRAMEWORKS="$APP/Contents/Frameworks"
mkdir -p "$HELPER" "$FRAMEWORKS" "$APP/Contents/Resources"
cp "$SHELL_BIN" "$MACOS/$NAME"
cp "$DIGUP" "$HELPER/digup"
cp "$ENGINE" "$HELPER/search-anything-engine"
# PDFium, which the Rust engine's PDF reader loads by path (the shell tells it: `--pdfium Contents/Frameworks`). Not linked
# into any program, so it is signed here; the engine needs scripts/engine.entitlements to be let load it (see there).
cp "$PDFIUM" "$FRAMEWORKS/libpdfium.dylib"
# The builds keep line tables for readable backtraces while developing; the shipped copies drop debug symbols
# (names stay, so a crash report still names functions). Done before signing: stripping breaks a signature.
strip -S "$HELPER/digup" "$HELPER/search-anything-engine"
cp shell/src-tauri/icons/icon.icns "$APP/Contents/Resources/icon.icns"
# The third-party notices (Resources/THIRD-PARTY-NOTICES.txt: DigUp, llama.cpp, PDFium, the crates). Stops, naming the
# crate or library, when a license text is missing.
python3 -I scripts/notices.py mac "$APP/Contents/Resources/THIRD-PARTY-NOTICES.txt"

# Info.plist. LSUIElement: the shell is a menu bar app with no Dock icon (main.rs sets the same policy at start; the key
# keeps the Dock from showing it for the moment before). The folder texts are what macOS shows when the engines first read
# Desktop, Documents, Downloads or a removable disk, which it asks the app for.
PLIST="$APP/Contents/Info.plist"
FOLDERS="$NAME indexes the folders you choose so you can search them by what is inside. Everything stays on this Mac."
cat > "$PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict/></plist>
EOF
plist() { /usr/libexec/PlistBuddy -c "Add :$1 $2 $3" "$PLIST"; }
plist CFBundleDevelopmentRegion string en
plist CFBundleDisplayName string "$NAME"
plist CFBundleName string "$NAME"
plist CFBundleExecutable string "$NAME"
plist CFBundleIdentifier string "$BUNDLE_ID"
plist CFBundleIconFile string icon
plist CFBundleInfoDictionaryVersion string 6.0
plist CFBundlePackageType string APPL
plist CFBundleShortVersionString string "$VERSION"
plist CFBundleVersion string "$VERSION"
plist LSApplicationCategoryType string public.app-category.utilities
plist LSMinimumSystemVersion string 14.0
plist LSUIElement bool true
plist NSHighResolutionCapable bool true
for key in NSDesktopFolderUsageDescription NSDocumentsFolderUsageDescription NSDownloadsFolderUsageDescription \
    NSRemovableVolumesUsageDescription; do
  plist "$key" string "$FOLDERS"
done
plutil -lint "$PLIST" > /dev/null

# 3. Sign, inner programs first, then the app (which seals the program and the plist). The hardened runtime, as build.sh:
# llama.cpp compiles its Metal shaders at run time through Metal's own service, which it allows, so no entitlements.
sign() { codesign --force --options runtime --timestamp=none --sign "$IDENTITY" "$@"; }
sign "$FRAMEWORKS/libpdfium.dylib"
sign "$HELPER/digup"
sign --entitlements scripts/engine.entitlements "$HELPER/search-anything-engine"
sign "$APP"
echo "Signed $([[ $IDENTITY == - ]] && echo ad hoc || echo "with \"$IDENTITY\"")"

# 4. Checks.
for helper in digup search-anything-engine; do
  [[ -x $HELPER/$helper ]] || fail "$HELPER/$helper is missing or not executable"
done
codesign --verify --deep --strict --verbose=2 "$APP"
codesign --verify --strict "$FRAMEWORKS/libpdfium.dylib" || fail "libpdfium.dylib is not signed"
[[ -s $APP/Contents/Resources/THIRD-PARTY-NOTICES.txt ]] || fail "the notices are missing or empty"
# Each helper answers --help with its usage and exits: no index is opened, no model loaded.
"$HELPER/digup" --help | head -1
"$HELPER/search-anything-engine" --help | head -1
# The bundled engine must be able to load the bundled PDFium under the signature it was just given: its PDF worker reads a
# one-page PDF made here, with the bundle's own library path. A refusal by library validation shows as no answer.
CHECK=$(mktemp -d)
python3 -I - "$CHECK/one.pdf" <<'PY'
import sys
objs = ["<</Type/Catalog/Pages 2 0 R>>", "<</Type/Pages/Kids[3 0 R]/Count 1>>",
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>",
        None, "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>"]
stream = b"BT /F1 12 Tf 10 50 Td (packaging check words) Tj ET"
out = b"%PDF-1.4\n"; offsets = []
for i, o in enumerate(objs, 1):
    offsets.append(len(out))
    body = (b"<</Length %d>>\nstream\n" % len(stream) + stream + b"\nendstream") if o is None else o.encode()
    out += b"%d 0 obj\n" % i + body + b"\nendobj\n"
xref = len(out)
out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1) + b"".join(b"%010d 00000 n \n" % o for o in offsets)
out += b"trailer\n<</Size %d/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, xref)
open(sys.argv[1], "wb").write(out)
PY
"$HELPER/search-anything-engine" extract pdf 20000 "$FRAMEWORKS" 0 30 < "$CHECK/one.pdf" > "$CHECK/answer" \
  || { rm -rf "$CHECK"; fail "the bundled engine could not read a PDF with the bundled PDFium (library validation? see scripts/engine.entitlements)"; }
[[ -s $CHECK/answer ]] || { rm -rf "$CHECK"; fail "the bundled engine's PDF worker gave no answer"; }
grep -q "packaging check words" "$CHECK/answer" || { rm -rf "$CHECK"; fail "the bundled engine's PDF worker did not return the words of the check PDF"; }
rm -rf "$CHECK"
echo "the bundled engine reads a PDF with the bundled PDFium"
# Nothing links a library from a build folder: only the system's.
bad=0
for program in "$MACOS/$NAME" "$HELPER/digup" "$HELPER/search-anything-engine"; do
  stray=$(otool -L "$program" | tail -n +2 | awk '{print $1}' | grep -vE '^(/System/Library/|/usr/lib/)' || true)
  if [[ -n $stray ]]; then
    echo "$program links: $stray" >&2
    bad=1
  fi
done
[[ $bad == 0 ]] || fail "a program links a library outside the system's"
echo "no program links a library from a build folder"

echo "Built $APP"
du -sh "$APP"
du -sh "$MACOS/$NAME" "$HELPER/digup" "$HELPER/search-anything-engine" "$APP/Contents/Resources"
