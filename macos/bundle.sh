#!/bin/sh
# Build Sashlight.app, on a Mac. It ends up in the folder given, or in target/macos.
# TARGETS can list several Rust targets, to make one app for both Apple and Intel processors.
set -eu
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target}
out=${1:-$target/macos}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
export MACOSX_DEPLOYMENT_TARGET=11.0

app=$out/Sashlight.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
if [ -n "${TARGETS:-}" ]; then
    set --
    for t in $TARGETS; do
        cargo build --release --locked --target "$t"
        set -- "$@" "$target/$t/release/sashlight"
    done
    lipo -create -output "$app/Contents/MacOS/sashlight" "$@"
else
    cargo build --release --locked
    cp "$target/release/sashlight" "$app/Contents/MacOS/sashlight"
fi
sed "s/VERSION/$version/" macos/Info.plist > "$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/Sashlight.iconset"
# Without the smallest sizes: their blurry edges make macOS put the icon on a grey tile
for size in 128 256 512; do
    double=$((size * 2))
    sips -s format png -z $size $size macos/icon.svg --out "$tmp/Sashlight.iconset/icon_${size}x$size.png" > /dev/null
    sips -s format png -z $double $double macos/icon.svg --out "$tmp/Sashlight.iconset/icon_${size}x$size@2x.png" > /dev/null
done
iconutil -c icns -o "$app/Contents/Resources/Sashlight.icns" "$tmp/Sashlight.iconset"

cp LICENSE "$app/Contents/Resources/"
python3 licenses/collect.py > "$app/Contents/Resources/THIRD-PARTY-LICENSES.txt"
# Not a signature from Apple, but Macs with Apple processors don't start programs without any
codesign --force --sign - "$app"
echo "Built $app"
