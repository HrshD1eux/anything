#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-}"
if [ -z "$VERSION" ]; then
  VERSION="$(python3 -c 'import re; print(re.search(r"version\s*=\s*\"(\d+\.\d+\.\d+)\"", open("Cargo.toml").read()).group(1))')"
fi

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
  "$DEB_ROOT/usr/lib/systemd/user"

cp "target/release/anything" "$DEB_ROOT/usr/bin/anything"
cp "target/release/anything-service" "$DEB_ROOT/usr/bin/anything-service"
cp "target/release/anything-cli" "$DEB_ROOT/usr/bin/anything-cli"
chmod 755 "$DEB_ROOT/usr/bin/anything" "$DEB_ROOT/usr/bin/anything-service" "$DEB_ROOT/usr/bin/anything-cli"

python3 - <<'PY' "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps/anything.png"
import struct, sys, zlib

size = 256
rows = []
cx, cy = 110, 110
for y in range(size):
    row = bytearray([0])
    for x in range(size):
        dx = max(abs(x - 127.5) - 90, 0)
        dy = max(abs(y - 127.5) - 90, 0)
        inside = (dx * dx + dy * dy) <= 32 * 32
        if not inside:
            row.extend((0, 0, 0, 0))
            continue
        r, g, b, a = 34, 118, 230, 255
        dist = ((x - cx) ** 2 + (y - cy) ** 2) ** 0.5
        if 38 <= dist <= 54:
            r, g, b = 255, 255, 255
        elif 140 <= x <= 205 and 140 <= y <= 205 and abs(x - y) <= 11:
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

cat > "$DEB_ROOT/usr/share/applications/anything.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Anything
Comment=Fast desktop file search, disk usage analyzer, and duplicate finder
Exec=/usr/bin/anything
Icon=anything
Terminal=false
Categories=Utility;FileTools;
Keywords=search;files;disk;duplicates;
EOF

cat > "$DEB_ROOT/usr/lib/systemd/user/anything.service" <<'EOF'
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
Maintainer: Anything Contributors <https://github.com/HrshD1eux/anything>
Depends: libc6, libxkbcommon0, libxcb1, libgl1 | libgl1-mesa-glx, libgtk-3-0 | libgtk-3-0t64
Description: Fast desktop file search, disk usage analyzer, and duplicate finder
 Anything provides instant local file indexing, search, folder disk-usage analysis,
 and BLAKE3 duplicate detection.
EOF

chmod 755 "$DEB_ROOT/DEBIAN"
DEB_OUT="$DIST_DIR/anything_${VERSION}_${DEB_ARCH}.deb"
rm -f "$DEB_OUT"
dpkg-deb --build --root-owner-group "$DEB_ROOT" "$DEB_OUT"

# Also package a portable tar.gz with install.sh / uninstall.sh for non-Debian distros
TAR_ROOT="$STAGE/anything-${VERSION}-linux-${UNAME_ARCH}"
mkdir -p "$TAR_ROOT"
cp "target/release/anything" "$TAR_ROOT/anything"
cp "target/release/anything-service" "$TAR_ROOT/anything-service"
cp "target/release/anything-cli" "$TAR_ROOT/anything-cli"
cp "$DEB_ROOT/usr/share/applications/anything.desktop" "$TAR_ROOT/anything.desktop"
cp "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps/anything.png" "$TAR_ROOT/anything.png"
cp "README.md" "$TAR_ROOT/README.md"
cp "LICENSE" "$TAR_ROOT/LICENSE"

cat > "$TAR_ROOT/install.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
PREFIX="${PREFIX:-/usr/local}"
DIR="$(cd "$(dirname "$0")" && pwd)"
install -Dm755 "$DIR/anything" "$PREFIX/bin/anything"
install -Dm755 "$DIR/anything-service" "$PREFIX/bin/anything-service"
install -Dm755 "$DIR/anything-cli" "$PREFIX/bin/anything-cli"
install -Dm644 "$DIR/anything.png" "/usr/local/share/icons/hicolor/256x256/apps/anything.png" 2>/dev/null || true
sed "s|Exec=/usr/bin/anything|Exec=$PREFIX/bin/anything|" "$DIR/anything.desktop" > /usr/local/share/applications/anything.desktop 2>/dev/null || true
echo "Installed Anything to $PREFIX/bin"
EOF
chmod +x "$TAR_ROOT/install.sh"

cat > "$TAR_ROOT/uninstall.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
PREFIX="${PREFIX:-/usr/local}"
rm -f "$PREFIX/bin/anything" "$PREFIX/bin/anything-service" "$PREFIX/bin/anything-cli"
rm -f /usr/local/share/applications/anything.desktop
rm -f /usr/local/share/icons/hicolor/256x256/apps/anything.png
echo "Removed Anything from $PREFIX/bin"
EOF
chmod +x "$TAR_ROOT/uninstall.sh"

TAR_OUT="$DIST_DIR/anything-${VERSION}-linux-${UNAME_ARCH}.tar.gz"
rm -f "$TAR_OUT"
tar -C "$STAGE" -czf "$TAR_OUT" "anything-${VERSION}-linux-${UNAME_ARCH}"

echo "Created Linux artifacts:"
ls -lh "$DEB_OUT" "$TAR_OUT"
