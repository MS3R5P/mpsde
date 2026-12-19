#!/usr/bin/env bash
# Install the Microchip tools MPSDE needs, using Microchip's own installers.
#
#   scripts/install-microchip.sh            open the download pages, then run the installers found in ~/Downloads
#   scripts/install-microchip.sh FILE...    run these installers (MPLAB X .tar/.sh/.dmg, XC compilers .run/.dmg)
#   scripts/install-microchip.sh --check    only show what MPSDE finds
#
# MPSDE needs:
#   - MPLAB X IDE: for MDB (mdb.sh, the command-line debugger) and the device packs
#   - the MPLAB XC compiler for your chip: XC8 (PIC10/12/16/18), XC16 or XC-DSC (PIC24, dsPIC),
#     XC32 (PIC32). MPSDE uses its preprocessor and, where it has them, nm and readelf.
#
# Microchip's licenses do not allow anyone else to redistribute these tools, so this script never
# downloads or bundles them. You download them yourself from microchip.com and accept Microchip's
# license in their installer; the script only finds the files and starts the installers. It never
# answers the license questions for you (no unattended mode).
set -euo pipefail

MPLABX_PAGE="https://www.microchip.com/en-us/tools-resources/develop/mplab-x-ide"
XC_PAGE="https://www.microchip.com/en-us/tools-resources/develop/mplab-xc-compilers"
DOWNLOADS="${XDG_DOWNLOAD_DIR:-$HOME/Downloads}"

case "$(uname -s)" in
    Darwin) OS=mac; ROOT="${MPSDE_MICROCHIP_DIR:-/Applications/microchip}" ;;
    Linux) OS=linux; ROOT="${MPSDE_MICROCHIP_DIR:-/opt/microchip}" ;;
    *) echo "MPSDE runs on macOS and Linux; on $(uname -s) use Microchip's installers directly." >&2; exit 1 ;;
esac
# a user-local install (no root) lives in ~/microchip; MPSDE looks there too
if [ -z "${MPSDE_MICROCHIP_DIR:-}" ] && [ ! -d "$ROOT" ] && [ -d "$HOME/microchip" ]; then ROOT="$HOME/microchip"; fi

say() { printf '\n== %s\n' "$*"; }

# the folder with the highest version number in $1 (v6.35, v3.31.01, ...)
newest() {
    [ -d "$1" ] || return 0
    find "$1" -mindepth 1 -maxdepth 1 -type d -name 'v[0-9]*' | sort -V | tail -n1
}

check() {
    say "What MPSDE finds in $ROOT"
    local ok=1 x mdb tc=""
    x="$(newest "$ROOT/mplabx")"
    mdb="${x:+$x/mplab_platform/bin/mdb.sh}"
    if [ -z "$mdb" ] || [ ! -x "$mdb" ]; then
        x="$(newest "$ROOT/mdb")"
        mdb="${x:+$x/bin/mdb}"
        [ -n "$mdb" ] && [ -x "$mdb" ] || mdb="$(command -v mdb || true)"
    fi
    if [ -n "$mdb" ] && [ -x "$mdb" ]; then echo "  MDB:      $mdb"; else echo "  MDB:      not found (install MPLAB X IDE)"; ok=0; fi
    for c in xc8 xc16 xc-dsc xc32; do
        x="$(newest "$ROOT/$c")"
        if [ -n "$x" ] && [ -d "$x/bin" ]; then echo "  $(printf '%-9s' "$c:") $x"; tc=1; fi
    done
    if [ -z "$tc" ]; then echo "  Compiler: not found (install the MPLAB XC compiler for your chip)"; ok=0; fi
    if [ "$OS" = linux ] && [ -n "$mdb" ]; then
        if ls /etc/udev/rules.d/ 2>/dev/null | grep -qi microchip; then
            echo "  USB:      Microchip udev rules present"
        else
            echo "  USB:      no Microchip udev rules in /etc/udev/rules.d (the MPLAB X installer adds them;"
            echo "            without them the PICkit/ICD/Snap may only work as root)"
        fi
    fi
    [ "$ok" = 1 ] && echo "  All set." || true
    return 0
}

open_url() {
    if [ "$OS" = mac ]; then open "$1"; elif command -v xdg-open >/dev/null; then xdg-open "$1" >/dev/null 2>&1 & else echo "  open: $1"; fi
}

# The newest installer of each tool in the downloads folder: MPLAB X, then every XC compiler.
newest_file() {
    find "$DOWNLOADS" -maxdepth 2 -type f -iname "$1" 2>/dev/null | sort -V | tail -n1
}

find_installers() {
    local mplabx c f
    if [ "$OS" = mac ]; then
        mplabx="$(newest_file 'MPLABX-v*.dmg')"
    else
        mplabx="$(newest_file 'MPLABX-v*linux*.tar')"
        [ -n "$mplabx" ] || mplabx="$(newest_file 'MPLABX-v*linux*.sh')"
    fi
    [ -n "$mplabx" ] && echo "$mplabx"
    for c in xc8 xc16 xc-dsc xc32; do
        if [ "$OS" = mac ]; then f="$(newest_file "$c-v*.dmg")"; else f="$(newest_file "$c-v*linux*.run")"; fi
        [ -n "$f" ] && echo "$f"
    done
    return 0
}

run_installer() {
    local f="$1" name
    name="$(basename "$f")"
    say "Installing $name"
    case "$name" in
        *.dmg)
            echo "  Opening the disk image: run the installer in it and accept Microchip's license there."
            open "$f"
            read -r -p "  Press Enter when the installer has finished... " _
            ;;
        *.tar)
            local tmp
            tmp="$(mktemp -d)"
            tar -xf "$f" -C "$tmp"
            local sh
            sh="$(find "$tmp" -maxdepth 2 -name '*.sh' | head -n1)"
            [ -n "$sh" ] || { echo "  no installer script in $name" >&2; rm -rf "$tmp"; return 1; }
            chmod +x "$sh"
            echo "  Microchip's installer needs root to install into $ROOT; it will show its license."
            sudo "$sh"
            rm -rf "$tmp"
            ;;
        *.sh | *.run)
            chmod +x "$f"
            echo "  Microchip's installer needs root to install into $ROOT; it will show its license."
            sudo "$f"
            ;;
        *) echo "  not a Microchip installer this script knows: $name" >&2; return 1 ;;
    esac
}

if [ "${1:-}" = "--check" ]; then
    check
    exit 0
fi

if [ $# -gt 0 ]; then
    for f in "$@"; do run_installer "$f"; done
    check
    exit 0
fi

check
say "Download the installers"
cat <<EOF
  Download these from Microchip's site (you may need a free myMicrochip account) and accept
  their licenses there. Pick the $( [ "$OS" = mac ] && echo macOS || echo Linux ) installers.

    MPLAB X IDE:       $MPLABX_PAGE
    MPLAB XC compiler: $XC_PAGE
                       XC8: PIC10/12/16/18   XC16 or XC-DSC: PIC24, dsPIC   XC32: PIC32

  Save them in $DOWNLOADS (or pass their paths to this script).
EOF
read -r -p "  Open both pages in the browser now? [Y/n] " a
case "$a" in [nN]*) ;; *) open_url "$MPLABX_PAGE"; open_url "$XC_PAGE" ;; esac
read -r -p "  Press Enter when the downloads are done... " _

mapfile -t found < <(find_installers)
if [ "${#found[@]}" -eq 0 ]; then
    echo "  No Microchip installers found in $DOWNLOADS. Pass their paths: $0 FILE..." >&2
    exit 1
fi
say "Found"
printf '  %s\n' "${found[@]}"
read -r -p "  Run these installers one after the other? [Y/n] " a
case "$a" in [nN]*) exit 0 ;; esac
for f in "${found[@]}"; do run_installer "$f"; done
check
if [ "$OS" = linux ]; then
    echo
    echo "  Unplug and plug the debug probe back in so the new udev rules apply."
fi
echo "  Close the MPLAB X IDE while you debug with MPSDE: a debug probe works with one program at a time."
