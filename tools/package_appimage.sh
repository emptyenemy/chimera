#!/usr/bin/env bash
# Run after the verified portable archive has been built.
set -euo pipefail
cd "$(dirname "$0")/.."
test "$(uname -sm)" = "Linux x86_64"
version=$(awk -F '"' '/^version = /{print $2; exit}' Cargo.toml)
stage=$(mktemp -d "$PWD/target/appimage.XXXXXX")
trap 'find "$stage" -depth -delete' EXIT
name="Chimera-$version-rust-linux-x86_64"
unzip -q "target/dist/$name.zip" -x chimera -d "$stage/defaults"
export APPIMAGE_EXTRACT_AND_RUN=1
frontend/node_modules/.bin/tauri bundle --ci --bundles appimage \
    --config "{\"bundle\":{\"active\":true,\"resources\":{\"${stage#"$PWD/"}/defaults/\":\"defaults/\"}}}"
image="$PWD/target/dist/$name.AppImage"
cp target/release/bundle/appimage/*.AppImage "$image"
chmod +x "$image"
cd "$stage"
"$image" --appimage-extract >/dev/null
test -f squashfs-root/usr/lib/chimera/defaults/manifest.txt
HOME="$stage/home" XDG_DATA_HOME="$stage/data" APPDIR="$stage/squashfs-root" \
    ./squashfs-root/AppRun lists validate --json >check.json
test -s data/chimera/strategies/general.txt
