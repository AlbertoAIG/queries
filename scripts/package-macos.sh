#!/usr/bin/env bash
# Empaqueta Queries como aplicación de macOS (Queries.app) y la comprime en un .zip.
# Uso: scripts/package-macos.sh <ruta al binario> <zip de salida>
set -euo pipefail
BIN="${1:-target/release/queries}"
OUT="${2:-dist/Queries-macos-arm64.zip}"
mkdir -p "$(dirname "$OUT")"
OUT="$(cd "$(dirname "$OUT")" && pwd)/$(basename "$OUT")"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | cut -d'"' -f2)"
WORK="$(mktemp -d)"
APP="$WORK/Queries.app"

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/queries"
chmod +x "$APP/Contents/MacOS/queries"

# icono .icns a partir de assets/icon.png
ICONSET="$WORK/icon.iconset"
mkdir -p "$ICONSET"
for s in 16 32 64 128 256; do
  sips -z $s $s "$ROOT/assets/icon.png" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
done
cp "$ICONSET/icon_32x32.png" "$ICONSET/icon_16x16@2x.png"
cp "$ICONSET/icon_64x64.png" "$ICONSET/icon_32x32@2x.png"
cp "$ICONSET/icon_256x256.png" "$ICONSET/icon_128x128@2x.png"
rm "$ICONSET/icon_64x64.png"
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Queries.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Queries</string>
  <key>CFBundleDisplayName</key><string>Queries</string>
  <key>CFBundleIdentifier</key><string>io.github.albertoaig.queries</string>
  <key>CFBundleExecutable</key><string>queries</string>
  <key>CFBundleIconFile</key><string>Queries</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# firma ad hoc (sin certificado): obligatoria para ejecutar binarios ARM
codesign --force --deep --sign - "$APP"

rm -f "$OUT"
xattr -cr "$APP" 2>/dev/null || true
ditto -c -k --norsrc --noextattr --keepParent "$APP" "$OUT"
rm -rf "$WORK"
echo "Listo: $OUT"
