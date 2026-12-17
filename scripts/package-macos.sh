#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-}"
if [ -z "$VERSION" ]; then
  VERSION="$(python3 -c 'import re; print(re.search(r"version\s*=\s*\"(\d+\.\d+\.\d+)\"", open("Cargo.toml").read()).group(1))')"
fi

ARCH="$(uname -m)"
DIST_DIR="${DIST_DIR:-dist}"
mkdir -p "$DIST_DIR"

cargo build --release --workspace

STAGE_DIR="$DIST_DIR/macos-stage"
rm -rf "$STAGE_DIR"
APP_DIR="$STAGE_DIR/Anything.app"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "target/release/anything" "$APP_DIR/Contents/MacOS/anything"
cp "target/release/anything-service" "$APP_DIR/Contents/MacOS/anything-service"
cp "target/release/anything-cli" "$APP_DIR/Contents/MacOS/anything-cli"
chmod +x "$APP_DIR/Contents/MacOS/anything" "$APP_DIR/Contents/MacOS/anything-service" "$APP_DIR/Contents/MacOS/anything-cli"

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>anything</string>
  <key>CFBundleIdentifier</key>
  <string>io.github.hrshd1eux.anything</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Anything</string>
  <key>CFBundleDisplayName</key>
  <string>Anything</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>CFBundleIconFile</key>
  <string>Anything</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
EOF

# Generate a clean PNG icon and convert it into Anything.icns via sips + iconutil
ICON_PNG="$STAGE_DIR/icon_512.png"
python3 - <<'PY' "$ICON_PNG"
import struct, sys, zlib

size = 512
rows = []
cx, cy = 220, 220
for y in range(size):
    row = bytearray([0])
    for x in range(size):
        # Rounded square background (#2276E6) with white magnifying glass
        dx = max(abs(x - 255.5) - 180, 0)
        dy = max(abs(y - 255.5) - 180, 0)
        inside = (dx * dx + dy * dy) <= 64 * 64
        if not inside:
            row.extend((0, 0, 0, 0))
            continue
        r, g, b, a = 34, 118, 230, 255
        dist = ((x - cx) ** 2 + (y - cy) ** 2) ** 0.5
        if 76 <= dist <= 108:
            r, g, b = 255, 255, 255
        elif 280 <= x <= 410 and 280 <= y <= 410 and abs(x - y) <= 22:
            r, g, b = 255, 255, 255
        row.extend((r, g, b, a))
    rows.append(bytes(row))

raw = zlib.compress(b"".join(rows), 9)
def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

png = b"\x89PNG\r\n\x1a\n"
png += chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
png += chunk(b"IDAT", raw)
png += chunk(b"IEND", b"")
open(sys.argv[1], "wb").write(png)
PY

ICONSET="$STAGE_DIR/Anything.iconset"
mkdir -p "$ICONSET"
sips -z 16 16     "$ICON_PNG" --out "$ICONSET/icon_16x16.png" >/dev/null
sips -z 32 32     "$ICON_PNG" --out "$ICONSET/icon_16x16@2x.png" >/dev/null
sips -z 32 32     "$ICON_PNG" --out "$ICONSET/icon_32x32.png" >/dev/null
sips -z 64 64     "$ICON_PNG" --out "$ICONSET/icon_32x32@2x.png" >/dev/null
sips -z 128 128   "$ICON_PNG" --out "$ICONSET/icon_128x128.png" >/dev/null
sips -z 256 256   "$ICON_PNG" --out "$ICONSET/icon_128x128@2x.png" >/dev/null
sips -z 256 256   "$ICON_PNG" --out "$ICONSET/icon_256x256.png" >/dev/null
sips -z 512 512   "$ICON_PNG" --out "$ICONSET/icon_256x256@2x.png" >/dev/null
sips -z 512 512   "$ICON_PNG" --out "$ICONSET/icon_512x512.png" >/dev/null
iconutil -c icns "$ICONSET" -o "$APP_DIR/Contents/Resources/Anything.icns"

# Create .dmg image with Applications drag-link
DMG_SRC="$STAGE_DIR/dmg-root"
mkdir -p "$DMG_SRC"
cp -R "$APP_DIR" "$DMG_SRC/Anything.app"
cp "README.md" "$DMG_SRC/README.md"
cp "LICENSE" "$DMG_SRC/LICENSE"
ln -s /Applications "$DMG_SRC/Applications"

DMG_OUT="$DIST_DIR/Anything-${VERSION}-macos-${ARCH}.dmg"
rm -f "$DMG_OUT"
hdiutil create -volname "Anything ${VERSION}" -srcfolder "$DMG_SRC" -ov -format UDZO "$DMG_OUT"

# Create .pkg installer (installs Anything.app into /Applications and CLI/service into /usr/local/bin)
PKG_ROOT="$STAGE_DIR/pkg-root"
mkdir -p "$PKG_ROOT/Applications" "$PKG_ROOT/usr/local/bin"
cp -R "$APP_DIR" "$PKG_ROOT/Applications/Anything.app"
cp "target/release/anything-cli" "$PKG_ROOT/usr/local/bin/anything-cli"
cp "target/release/anything-service" "$PKG_ROOT/usr/local/bin/anything-service"

PKG_OUT="$DIST_DIR/Anything-${VERSION}-macos-${ARCH}.pkg"
rm -f "$PKG_OUT"
pkgbuild \
  --root "$PKG_ROOT" \
  --identifier "io.github.hrshd1eux.anything" \
  --version "$VERSION" \
  --install-location "/" \
  "$PKG_OUT"

# Create portable .tar.gz + .zip bundle
PORT_DIR="$STAGE_DIR/Anything-${VERSION}-macos-${ARCH}-portable"
rm -rf "$PORT_DIR"
mkdir -p "$PORT_DIR"
cp -R "$APP_DIR" "$PORT_DIR/Anything.app"
cp "target/release/anything" "$PORT_DIR/anything"
cp "target/release/anything-service" "$PORT_DIR/anything-service"
cp "target/release/anything-cli" "$PORT_DIR/anything-cli"
cp "README.md" "$PORT_DIR/README.md"
cp "LICENSE" "$PORT_DIR/LICENSE"

PORT_TGZ="$DIST_DIR/Anything-${VERSION}-macos-${ARCH}-portable.tar.gz"
rm -f "$PORT_TGZ"
tar -C "$STAGE_DIR" -czf "$PORT_TGZ" "Anything-${VERSION}-macos-${ARCH}-portable"

PORT_ZIP="$DIST_DIR/Anything-${VERSION}-macos-${ARCH}-portable.zip"
rm -f "$PORT_ZIP"
(cd "$STAGE_DIR" && ditto -c -k --sequesterRsrc --keepParent "Anything-${VERSION}-macos-${ARCH}-portable" "../../$PORT_ZIP")

echo "Created macOS artifacts:"
ls -lh "$DMG_OUT" "$PKG_OUT" "$PORT_TGZ" "$PORT_ZIP"
