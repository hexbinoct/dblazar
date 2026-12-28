#!/bin/sh
# Installs DBlazar for the current user (no root): the program into ~/.local/bin, plus a menu
# entry and icon. Remove it again with: ./install.sh --uninstall
set -eu
cd "$(dirname "$0")"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
bin="$HOME/.local/bin/dblazar"
desktop="$data/applications/dblazar.desktop"
icon="$data/icons/hicolor/256x256/apps/dblazar.png"

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$bin" "$desktop" "$icon"
    echo "Removed. Settings stay in ${XDG_CONFIG_HOME:-$HOME/.config}/dblazar."
    exit
fi

install -Dm755 dblazar "$bin"
install -Dm644 dblazar.png "$icon"
install -Dm644 dblazar.desktop "$desktop"
# The full path: ~/.local/bin is not on every desktop's PATH.
sed -i "s|^Exec=dblazar|Exec=\"$bin\"|" "$desktop"
echo "Installed $bin"
