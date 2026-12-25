#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-}"
if [ -z "$VERSION" ]; then
  VERSION="$(python3 -c 'import re; print(re.search(r"version\s*=\s*\"(\d+\.\d+\.\d+)\"", open("Cargo.toml").read()).group(1))')"
fi

APP_ID="${APP_ID:-com.hrshd1eux.anything}"
RUST_TARGET="${RUST_TARGET:-}"
DIST_DIR="${DIST_DIR:-dist}"
mkdir -p "$DIST_DIR"

if [ -n "$RUST_TARGET" ]; then
  rustup target add "$RUST_TARGET" >/dev/null 2>&1 || true
  cargo build --release --workspace --target "$RUST_TARGET"
  BIN_DIR="target/${RUST_TARGET}/release"
  case "$RUST_TARGET" in
    x86_64-*) ARCH="x86_64" ;;
    aarch64-*) ARCH="arm64" ;;
    *) ARCH="$(uname -m)" ;;
  esac
else
  cargo build --release --workspace
  BIN_DIR="target/release"
  ARCH="$(uname -m)"
fi

STAGE_DIR="$DIST_DIR/macos-stage-${ARCH}"
rm -rf "$STAGE_DIR"
APP_DIR="$STAGE_DIR/Anything.app"
mkdir -p "$APP_DIR/Contents/MacOS/locales" "$APP_DIR/Contents/Resources"

cp "$BIN_DIR/anything" "$APP_DIR/Contents/MacOS/anything"
cp "$BIN_DIR/anything-service" "$APP_DIR/Contents/MacOS/anything-service"
cp "$BIN_DIR/anything-cli" "$APP_DIR/Contents/MacOS/anything-cli"
cp crates/anything-ui/locales/*.json "$APP_DIR/Contents/MacOS/locales/"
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
  <string>${APP_ID}</string>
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

# Build Anything.icns from the repo's official docs/assets/icon.png (or generate fallback if missing)
ICON_PNG="$STAGE_DIR/icon_512.png"
if [ -f "docs/assets/icon.png" ]; then
  sips -z 512 512 "docs/assets/icon.png" --out "$ICON_PNG" >/dev/null
else
  cp "docs/assets/icon-32.png" "$ICON_PNG"
fi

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

# Code signing: use Apple Developer ID certificate if MACOS_CERT_P12_BASE64 is configured;
# otherwise apply designated ad-hoc signature bound to ${APP_ID} so Apple Silicon accepts Mach-O slices cleanly.
SIGN_ID="-"
TEMP_KEYCHAIN=""
cleanup_keychain() {
  if [ -n "$TEMP_KEYCHAIN" ]; then
    security delete-keychain "$TEMP_KEYCHAIN" >/dev/null 2>&1 || true
  fi
}
trap cleanup_keychain EXIT

if [ -n "${MACOS_CERT_P12_BASE64:-}" ] && [ -n "${MACOS_CERT_PASSWORD:-}" ]; then
  TEMP_KEYCHAIN="$RUNNER_TEMP/anything-build.keychain-db"
  KEYCHAIN_PASS="${MACOS_KEYCHAIN_PASSWORD:-temp_keychain_pass}"
  P12_PATH="$STAGE_DIR/cert.p12"
  echo "$MACOS_CERT_P12_BASE64" | base64 --decode > "$P12_PATH"
  security create-keychain -p "$KEYCHAIN_PASS" "$TEMP_KEYCHAIN"
  security set-keychain-settings -lut 21600 "$TEMP_KEYCHAIN"
  security unlock-keychain -p "$KEYCHAIN_PASS" "$TEMP_KEYCHAIN"
  security import "$P12_PATH" -P "$MACOS_CERT_PASSWORD" -A -t cert -f pkcs12 -k "$TEMP_KEYCHAIN"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KEYCHAIN_PASS" "$TEMP_KEYCHAIN"
  security list-keychains -d user -s "$TEMP_KEYCHAIN"
  SIGN_ID="$(security find-identity -v -p codesigning "$TEMP_KEYCHAIN" | awk -F'"' '/Developer ID Application|Code Signing/{print $2; exit}')"
  SIGN_ID="${SIGN_ID:--}"
  rm -f "$P12_PATH"
fi

if [ "$SIGN_ID" = "-" ]; then
  codesign --force --deep --sign - --identifier "${APP_ID}" "$APP_DIR"
  codesign --force --sign - --identifier "${APP_ID}.service" "$BIN_DIR/anything-service"
  codesign --force --sign - --identifier "${APP_ID}.cli" "$BIN_DIR/anything-cli"
else
  codesign --force --deep --options runtime --timestamp --sign "$SIGN_ID" --identifier "${APP_ID}" "$APP_DIR"
  codesign --force --options runtime --timestamp --sign "$SIGN_ID" --identifier "${APP_ID}.service" "$BIN_DIR/anything-service"
  codesign --force --options runtime --timestamp --sign "$SIGN_ID" --identifier "${APP_ID}.cli" "$BIN_DIR/anything-cli"
fi
codesign --verify --deep --strict "$APP_DIR"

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
if [ "$SIGN_ID" != "-" ]; then
  codesign --force --timestamp --sign "$SIGN_ID" "$DMG_OUT"
fi

# Create .pkg installer (installs Anything.app into /Applications and CLI/service into /usr/local/bin)
PKG_ROOT="$STAGE_DIR/pkg-root"
mkdir -p "$PKG_ROOT/Applications" "$PKG_ROOT/usr/local/bin"
cp -R "$APP_DIR" "$PKG_ROOT/Applications/Anything.app"
cp "$BIN_DIR/anything-cli" "$PKG_ROOT/usr/local/bin/anything-cli"
cp "$BIN_DIR/anything-service" "$PKG_ROOT/usr/local/bin/anything-service"

PKG_OUT="$DIST_DIR/Anything-${VERSION}-macos-${ARCH}.pkg"
rm -f "$PKG_OUT"
pkgbuild \
  --root "$PKG_ROOT" \
  --identifier "${APP_ID}" \
  --version "$VERSION" \
  --install-location "/" \
  "$PKG_OUT"

# Create portable .tar.gz + .zip bundle
PORT_DIR="$STAGE_DIR/Anything-${VERSION}-macos-${ARCH}-portable"
rm -rf "$PORT_DIR"
mkdir -p "$PORT_DIR"
cp -R "$APP_DIR" "$PORT_DIR/Anything.app"
cp "$BIN_DIR/anything" "$PORT_DIR/anything"
cp "$BIN_DIR/anything-service" "$PORT_DIR/anything-service"
cp "$BIN_DIR/anything-cli" "$PORT_DIR/anything-cli"
cp "README.md" "$PORT_DIR/README.md"
cp "LICENSE" "$PORT_DIR/LICENSE"

PORT_TGZ="$DIST_DIR/Anything-${VERSION}-macos-${ARCH}-portable.tar.gz"
rm -f "$PORT_TGZ"
tar -C "$STAGE_DIR" -czf "$PORT_TGZ" "Anything-${VERSION}-macos-${ARCH}-portable"

PORT_ZIP="$DIST_DIR/Anything-${VERSION}-macos-${ARCH}-portable.zip"
rm -f "$PORT_ZIP"
(cd "$STAGE_DIR" && ditto -c -k --sequesterRsrc --keepParent "Anything-${VERSION}-macos-${ARCH}-portable" "../../$PORT_ZIP")

echo "Created macOS artifacts ($APP_ID):"
ls -lh "$DMG_OUT" "$PKG_OUT" "$PORT_TGZ" "$PORT_ZIP"
