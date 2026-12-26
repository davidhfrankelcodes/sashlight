#!/bin/sh
# Build Sashlight and install it for the current user. Set PREFIX to install elsewhere.
set -eu
cd "$(dirname "$0")"
prefix=${PREFIX:-$HOME/.local}
cargo build --release --locked
install -Dm755 target/release/sashlight "$prefix/bin/sashlight"
install -Dm644 assets/sashlight.desktop "$prefix/share/applications/sashlight.desktop"
install -Dm644 assets/sashlight.svg "$prefix/share/icons/hicolor/scalable/apps/sashlight.svg"
# Lets Xfce offer it as the default terminal
install -Dm644 assets/xfce-helper.desktop "$prefix/share/xfce4/helpers/sashlight.desktop"
echo "Installed $prefix/bin/sashlight"
