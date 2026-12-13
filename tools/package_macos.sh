#!/bin/bash
# Build the native window+CLI bundle on an Apple SDK host. Local ad-hoc
# signing only; no upload, keychain identity or notarization is required.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ "$(uname -s)" == Darwin ]] || { echo "Run on macOS with Xcode command line tools." >&2; exit 1; }
export MACOSX_DEPLOYMENT_TARGET=14.0
version=$(awk -F '"' '/^version = /{print $2; exit}' Cargo.toml)
mkdir -p target
stage=$(mktemp -d "$PWD/target/chimera-mac.XXXXXX")
trap 'find "$stage" -depth -delete' EXIT
app="$stage/Chimera.app"
contents="$app/Contents"
resources="$contents/Resources/Chimera"
mkdir -p "$resources" "$contents/MacOS" "$stage/Chimera.iconset"
test "$(uname -m)" = arm64
arch=$(rustc -vV | awk '/^host:/{print $2}' | cut -d- -f1)
ditto -x -k "target/dist/Chimera-$version-rust-macos-$arch.zip" "$resources"
mv "$resources/chimera" "$contents/MacOS/chimera"
chmod +x "$contents/MacOS/chimera"
lipo "$contents/MacOS/chimera" -verify_arch arm64
for size in 16 32 128 256 512; do
    for scale in 1 2; do
        suffix=""
        if [[ "$scale" == 2 ]]; then suffix="@2x"; fi
        sips -s format png -z "$((size*scale))" "$((size*scale))" assets/logo/chimera.png --out "$stage/Chimera.iconset/icon_${size}x${size}${suffix}.png" >/dev/null
    done
done
iconutil -c icns "$stage/Chimera.iconset" -o "$contents/Resources/Chimera.icns"
cat >"$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>chimera</string>
<key>CFBundleIdentifier</key><string>io.github.emptyenemy.chimera</string>
<key>CFBundleName</key><string>Chimera</string>
<key>CFBundleIconFile</key><string>Chimera</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>${version%%-*}</string>
<key>CFBundleShortVersionString</key><string>${version%%-*}</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
HOME="$stage/test-home" "$contents/MacOS/chimera" lists validate --json >"$stage/check.json"
test -f "$stage/test-home/Library/Application Support/Chimera/assets/zapret-mac/general.txt"
codesign --verify --strict "$app"
ditto -c -k --keepParent "$app" "target/dist/Chimera-$version-rust-macos-arm64.app.zip"
