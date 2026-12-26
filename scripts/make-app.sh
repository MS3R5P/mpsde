#!/usr/bin/env bash
# macOS: build mpsde and install it as a normal app (Spotlight, Launchpad, Dock). Linux: install-linux.sh.
#   scripts/make-app.sh                 -> /Applications/mpsde.app
#   scripts/make-app.sh ~/Applications  -> somewhere else
# Run it again after every change to the code to update the app.
# Needs: cargo, and for the icon rsvg-convert (brew install librsvg) and iconutil (macOS).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${1:-/Applications}"
APP="$DEST/mpsde.app"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | cut -d'"' -f2)"

cd "$ROOT"
cargo build --release

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/mpsde.app/Contents/MacOS" "$TMP/mpsde.app/Contents/Resources"
cp target/release/mpsde "$TMP/mpsde.app/Contents/MacOS/mpsde"

if command -v rsvg-convert >/dev/null; then
    SET="$TMP/mpsde.iconset"
    mkdir "$SET"
    for s in 16 32 128 256 512; do
        rsvg-convert -w $s -h $s assets/icon.svg -o "$SET/icon_${s}x${s}.png"
        rsvg-convert -w $((s * 2)) -h $((s * 2)) assets/icon.svg -o "$SET/icon_${s}x${s}@2x.png"
    done
    iconutil -c icns "$SET" -o "$TMP/mpsde.app/Contents/Resources/mpsde.icns"
fi

cat > "$TMP/mpsde.app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>mpsde</string>
    <key>CFBundleDisplayName</key><string>mpsde</string>
    <key>CFBundleIdentifier</key><string>app.mpsde</string>
    <key>CFBundleExecutable</key><string>mpsde</string>
    <key>CFBundleIconFile</key><string>mpsde</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <!-- a double click on a project opens it in MPSDE -->
    <key>UTExportedTypeDeclarations</key>
    <array><dict>
        <key>UTTypeIdentifier</key><string>app.mpsde.project</string>
        <key>UTTypeDescription</key><string>MPSDE project</string>
        <key>UTTypeConformsTo</key><array><string>public.plain-text</string></array>
        <key>UTTypeTagSpecification</key>
        <dict><key>public.filename-extension</key><array><string>mpsde</string></array></dict>
    </dict></array>
    <key>CFBundleDocumentTypes</key>
    <array><dict>
        <key>CFBundleTypeName</key><string>MPSDE project</string>
        <key>CFBundleTypeRole</key><string>Editor</string>
        <key>LSHandlerRank</key><string>Owner</string>
        <key>LSItemContentTypes</key><array><string>app.mpsde.project</string></array>
    </dict></array>
</dict>
</plist>
EOF

codesign --force --deep --sign - "$TMP/mpsde.app" >/dev/null
mkdir -p "$DEST"
rm -rf "$APP"
mv "$TMP/mpsde.app" "$APP"
# tell Spotlight and Launch Services about it now instead of whenever they notice
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP" || true
mdimport "$APP" 2>/dev/null || true
echo "installed $APP"
