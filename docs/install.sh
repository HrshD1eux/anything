#!/usr/bin/env bash
# Direct macOS & Linux CLI installer for Anything (GPL-3.0)
# Usage: curl -fsSL https://hrshd1eux.github.io/anything/install.sh | bash
set -euo pipefail

REPO="HrshD1eux/anything"
PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"
mkdir -p "$BIN_DIR"

OS="$(uname -s)"
ARCH="$(uname -m)"

JSON="$(curl -fsSL -H "User-Agent: anything-installer" "https://api.github.com/repos/$REPO/releases/latest")"
TAG="$(printf '%s' "$JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"])')"
VER="${TAG#v}"

case "$OS" in
  Darwin)
    ASSET_NAME="Anything-${VER}-macos-${ARCH}-portable.tar.gz"
    if [ "$ARCH" = "x86_64" ]; then
      # Fallback to arm64 universal check if x86_64 asset isn't present
      HAS_X64="$(printf '%s' "$JSON" | python3 -c "import json,sys; print(any(a['name']=='$ASSET_NAME' for a in json.load(sys.stdin)['assets']))")"
      if [ "$HAS_X64" != "True" ]; then
        ASSET_NAME="Anything-${VER}-macos-arm64-portable.tar.gz"
      fi
    fi
    ;;
  Linux)
    ASSET_NAME="anything-${VER}-linux-${ARCH}.tar.gz"
    ;;
  *)
    echo "Unsupported OS: $OS (use install.ps1 on Windows)" >&2
    exit 1
    ;;
esac

URL="https://github.com/$REPO/releases/download/$TAG/$ASSET_NAME"
SUMS_URL="https://github.com/$REPO/releases/download/$TAG/SHA256SUMS.txt"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Downloading $ASSET_NAME ($TAG)..."
curl -fsSL "$URL" -o "$TMP_DIR/$ASSET_NAME"

if curl -fsSL "$SUMS_URL" -o "$TMP_DIR/SHA256SUMS.txt" 2>/dev/null; then
  EXPECTED="$(awk -v name="$ASSET_NAME" '$2==name || $2=="*"name {print $1}' "$TMP_DIR/SHA256SUMS.txt" || true)"
  if [ -n "$EXPECTED" ]; then
    if command -v sha256sum >/dev/null 2>&1; then
      ACTUAL="$(sha256sum "$TMP_DIR/$ASSET_NAME" | awk '{print $1}')"
    else
      ACTUAL="$(shasum -a 256 "$TMP_DIR/$ASSET_NAME" | awk '{print $1}')"
    fi
    if [ "$ACTUAL" != "$EXPECTED" ]; then
      echo "SHA-256 verification failed for $ASSET_NAME" >&2
      exit 1
    fi
    echo "Verified SHA-256: $ACTUAL"
  fi
fi

tar -xzf "$TMP_DIR/$ASSET_NAME" -C "$TMP_DIR"
SRC_DIR="$(find "$TMP_DIR" -mindepth 1 -maxdepth 1 -type d | head -n 1)"

install -m 755 "$SRC_DIR/anything" "$BIN_DIR/anything"
install -m 755 "$SRC_DIR/anything-service" "$BIN_DIR/anything-service"
install -m 755 "$SRC_DIR/anything-cli" "$BIN_DIR/anything-cli"

if [ "$OS" = "Darwin" ] && [ -d "$SRC_DIR/Anything.app" ]; then
  APP_DST="${APPLICATIONS_DIR:-$HOME/Applications}"
  mkdir -p "$APP_DST"
  rm -rf "$APP_DST/Anything.app"
  cp -R "$SRC_DIR/Anything.app" "$APP_DST/Anything.app"
  echo "Installed Anything.app to $APP_DST/Anything.app"
fi

echo "Installed anything, anything-service, and anything-cli to $BIN_DIR"
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "Add '$BIN_DIR' to your PATH to run 'anything' directly." ;;
esac
