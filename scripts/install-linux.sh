#!/usr/bin/env bash
# Build mpsde and install it for the current user on Linux, with a menu entry
# (GNOME, KDE, wofi, rofi, ... anything that reads .desktop files).
#   scripts/install-linux.sh            -> ~/.local/bin/mpsde
#   scripts/install-linux.sh --remove   -> uninstall
# Run it again after every change to the code to update the installed copy.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$HOME/.local/bin"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
DESKTOP="$DATA/applications/mpsde.desktop"
ICON="$DATA/icons/hicolor/scalable/apps/mpsde.svg"

if [ "${1:-}" = "--remove" ]; then
    rm -f "$BIN/mpsde" "$DESKTOP" "$ICON"
    echo "removed mpsde"
    exit 0
fi

cd "$ROOT"
cargo build --release

install -Dm755 target/release/mpsde "$BIN/mpsde"
install -Dm644 assets/icon.svg "$ICON"
mkdir -p "$(dirname "$DESKTOP")"
cat > "$DESKTOP" <<EOF
[Desktop Entry]
Type=Application
Name=MPSDE
GenericName=PIC Debugger
Comment=Debug Microchip PIC/dsPIC firmware through MPLAB X's MDB
Exec=$BIN/mpsde %f
Icon=mpsde
Terminal=false
Categories=Development;Debugger;
Keywords=pic;dspic;mplab;mdb;debugger;firmware;
StartupWMClass=mpsde
EOF
command -v update-desktop-database >/dev/null && update-desktop-database "$DATA/applications" >/dev/null 2>&1 || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q "$DATA/icons/hicolor" 2>/dev/null || true
echo "installed $BIN/mpsde and $DESKTOP"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "note: $BIN is not on your PATH" ;; esac
