#!/bin/sh
# Installs Kite for the current user (no root needed). Run it again to update.
# To remove: rm ~/.local/bin/kite ~/.local/share/applications/kite.desktop ~/.local/share/icons/hicolor/*/apps/kite.png
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm755 "$here/kite" "$bin/kite"
sed "s|^Exec=kite|Exec=$bin/kite|" "$here/kite.desktop" > "$here/.kite.desktop.tmp"
install -Dm644 "$here/.kite.desktop.tmp" "$data/applications/kite.desktop"
rm -f "$here/.kite.desktop.tmp"
install -Dm644 "$here/kite.png" "$data/icons/hicolor/256x256/apps/kite.png"
command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$data/icons/hicolor" || true
echo "Installed to $bin/kite. It's in your app launcher as Kite."
