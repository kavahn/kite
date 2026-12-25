#!/bin/sh
# Installs Kite for the current user (no root needed).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm755 "$here/kite" "$bin/kite"
install -Dm644 "$here/kite.desktop" "$data/applications/kite.desktop"
install -Dm644 "$here/kite.png" "$data/icons/hicolor/256x256/apps/kite.png"
command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" || true
echo "Installed to $bin/kite. It's in your app launcher as Kite."
