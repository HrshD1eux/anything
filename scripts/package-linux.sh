#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-}"
if [ -z "$VERSION" ]; then
  VERSION="$(python3 -c 'import re; print(re.search(r"version\s*=\s*\"(\d+\.\d+\.\d+)\"", open("Cargo.toml").read()).group(1))')"
fi

APP_ID="${APP_ID:-com.hrshd1eux.anything}"
UNAME_ARCH="$(uname -m)"
case "$UNAME_ARCH" in
  x86_64) DEB_ARCH="amd64" ;;
  aarch64|arm64) DEB_ARCH="arm64" ;;
  *) DEB_ARCH="$UNAME_ARCH" ;;
esac

DIST_DIR="${DIST_DIR:-dist}"
mkdir -p "$DIST_DIR"

cargo build --release --workspace

STAGE="$DIST_DIR/linux-stage"
rm -rf "$STAGE"
DEB_ROOT="$STAGE/deb"
mkdir -p \
  "$DEB_ROOT/DEBIAN" \
  "$DEB_ROOT/usr/bin" \
  "$DEB_ROOT/usr/share/applications" \
  "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps" \
  "$DEB_ROOT/usr/share/anything/locales" \
  "$DEB_ROOT/usr/lib/systemd/user"

cp "target/release/anything" "$DEB_ROOT/usr/bin/anything"
cp "target/release/anything-service" "$DEB_ROOT/usr/bin/anything-service"
cp "target/release/anything-cli" "$DEB_ROOT/usr/bin/anything-cli"
cp crates/anything-ui/locales/*.json "$DEB_ROOT/usr/share/anything/locales/"
chmod 755 "$DEB_ROOT/usr/bin/anything" "$DEB_ROOT/usr/bin/anything-service" "$DEB_ROOT/usr/bin/anything-cli"

cp "docs/assets/icon.png" "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps/${APP_ID}.png"

cat > "$DEB_ROOT/usr/share/applications/${APP_ID}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Anything
Comment=Fast desktop file search, disk usage analyzer, and duplicate finder
Exec=/usr/bin/anything
Icon=${APP_ID}
StartupWMClass=anything
Terminal=false
Categories=Utility;FileTools;
Keywords=search;files;disk;duplicates;
EOF

cat > "$DEB_ROOT/usr/lib/systemd/user/${APP_ID}.service" <<'EOF'
[Unit]
Description=Anything File Indexing Daemon
After=default.target

[Service]
ExecStart=/usr/bin/anything-service --console
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF

cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: anything
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: HrshD1eux <hrshd1eux@proton.me>
Homepage: https://hrshd1eux.github.io/anything/
Description: Fast desktop file search, disk usage analyzer, and duplicate finder (${APP_ID})
 Anything provides instant local file indexing, search, folder disk-usage analysis,
 and BLAKE3 duplicate detection.
Depends: libc6, libxkbcommon0, libxcb1, libgl1 | libgl1-mesa-glx, libgtk-3-0 | libgtk-3-0t64
EOF

chmod 755 "$DEB_ROOT/DEBIAN"
DEB_OUT="$DIST_DIR/anything_${VERSION}_${DEB_ARCH}.deb"
rm -f "$DEB_OUT"
dpkg-deb --build --root-owner-group "$DEB_ROOT" "$DEB_OUT"

# Also package a portable tar.gz with install.sh / uninstall.sh for non-Debian distros
TAR_ROOT="$STAGE/anything-${VERSION}-linux-${UNAME_ARCH}"
mkdir -p "$TAR_ROOT/locales"
cp "target/release/anything" "$TAR_ROOT/anything"
cp "target/release/anything-service" "$TAR_ROOT/anything-service"
cp "target/release/anything-cli" "$TAR_ROOT/anything-cli"
cp crates/anything-ui/locales/*.json "$TAR_ROOT/locales/"
cp "$DEB_ROOT/usr/share/applications/${APP_ID}.desktop" "$TAR_ROOT/${APP_ID}.desktop"
cp "docs/assets/icon.png" "$TAR_ROOT/${APP_ID}.png"
cp "README.md" "$TAR_ROOT/README.md"
cp "LICENSE" "$TAR_ROOT/LICENSE"

cat > "$TAR_ROOT/install.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
PREFIX="\${PREFIX:-/usr/local}"
DIR="\$(cd "\$(dirname "\$0")" && pwd)"
install -Dm755 "\$DIR/anything" "\$PREFIX/bin/anything"
install -Dm755 "\$DIR/anything-service" "\$PREFIX/bin/anything-service"
install -Dm755 "\$DIR/anything-cli" "\$PREFIX/bin/anything-cli"
install -Dm644 "\$DIR/${APP_ID}.png" "/usr/local/share/icons/hicolor/256x256/apps/${APP_ID}.png" 2>/dev/null || true
sed "s|Exec=/usr/bin/anything|Exec=\$PREFIX/bin/anything|" "\$DIR/${APP_ID}.desktop" > "/usr/local/share/applications/${APP_ID}.desktop" 2>/dev/null || true
echo "Installed Anything (${APP_ID}) to \$PREFIX/bin"
EOF
chmod +x "$TAR_ROOT/install.sh"

cat > "$TAR_ROOT/uninstall.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
PREFIX="\${PREFIX:-/usr/local}"
rm -f "\$PREFIX/bin/anything" "\$PREFIX/bin/anything-service" "\$PREFIX/bin/anything-cli"
rm -f "/usr/local/share/applications/${APP_ID}.desktop"
rm -f "/usr/local/share/icons/hicolor/256x256/apps/${APP_ID}.png"
echo "Removed Anything (${APP_ID}) from \$PREFIX/bin"
EOF
chmod +x "$TAR_ROOT/uninstall.sh"

TAR_OUT="$DIST_DIR/anything-${VERSION}-linux-${UNAME_ARCH}.tar.gz"
rm -f "$TAR_OUT"
tar -C "$STAGE" -czf "$TAR_OUT" "anything-${VERSION}-linux-${UNAME_ARCH}"

echo "Created Linux artifacts ($APP_ID):"
ls -lh "$DEB_OUT" "$TAR_OUT"
