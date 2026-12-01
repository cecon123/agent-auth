#!/usr/bin/env sh
set -eu

REPO="cecon123/agent-auth"
INSTALL_DIR="${AGENT_AUTH_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${AGENT_AUTH_VERSION:-}"
CREATE_SYMLINKS="${AGENT_AUTH_SYMLINKS:-0}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --symlinks) CREATE_SYMLINKS=1 ;;
    --dir) shift; INSTALL_DIR="$1" ;;
    --version) shift; VERSION="$1" ;;
    -h|--help)
      echo "Usage: install.sh [--symlinks] [--dir <path>] [--version <vX.Y.Z>]"
      exit 0
      ;;
    *) echo "Unknown option: $1" >&2; exit 1 ;;
  esac
  shift
done

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH="$(uname -m)"

case "$OS/$ARCH" in
  linux/x86_64|linux/amd64) ASSET="agent-auth-linux-x86_64" ;;
  linux/aarch64|linux/arm64) ASSET="agent-auth-linux-aarch64" ;;
  *)
    echo "No prebuilt binary for $OS/$ARCH." >&2
    echo "Install from source with: cargo install --git https://github.com/$REPO" >&2
    exit 1
    ;;
esac

if [ -n "$VERSION" ]; then
  case "$VERSION" in v*) ;; *) VERSION="v$VERSION" ;; esac
  BASE_URL="https://github.com/$REPO/releases/download/$VERSION"
else
  BASE_URL="https://github.com/$REPO/releases/latest/download"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Downloading $ASSET from $BASE_URL..."
if ! curl -fsSL "$BASE_URL/$ASSET" -o "$TMP_DIR/$ASSET"; then
  echo "Failed to download prebuilt binary (has a GitHub Release been published yet?)." >&2
  if command -v cargo >/dev/null 2>&1; then
    echo "Falling back to cargo install from GitHub..."
    cargo install --git "https://github.com/$REPO" --force
    exit 0
  fi
  exit 1
fi

echo "Verifying SHA-256 checksum..."
curl -fsSL "$BASE_URL/checksums.txt" -o "$TMP_DIR/checksums.txt"
EXPECTED="$(awk -v f="$ASSET" '{sub(/^\*/, "", $2); if ($2 == f) {print $1; exit}}' "$TMP_DIR/checksums.txt")"
if [ -z "$EXPECTED" ]; then
  echo "Error: checksum for $ASSET not found in checksums.txt" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL="$(sha256sum "$TMP_DIR/$ASSET" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL="$(shasum -a 256 "$TMP_DIR/$ASSET" | awk '{print $1}')"
else
  echo "Error: sha256sum or shasum is required to verify download integrity" >&2
  exit 1
fi

if [ "$ACTUAL" != "$EXPECTED" ]; then
  echo "Error: SHA-256 mismatch! Expected $EXPECTED, got $ACTUAL" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
chmod 755 "$TMP_DIR/$ASSET"
mv "$TMP_DIR/$ASSET" "$INSTALL_DIR/agent-auth"
echo "Installed agent-auth to $INSTALL_DIR/agent-auth"

if [ "$CREATE_SYMLINKS" = "1" ]; then
  ln -sf "$INSTALL_DIR/agent-auth" "$INSTALL_DIR/agy-auth"
  ln -sf "$INSTALL_DIR/agent-auth" "$INSTALL_DIR/codex-auth"
  echo "Created symlinks: agy-auth, codex-auth -> $INSTALL_DIR/agent-auth"
fi

case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    echo ""
    echo "Note: $INSTALL_DIR is not in your PATH. Add this to your shell profile:"
    echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
    ;;
esac

echo "Done! Run 'agent-auth --help' to get started."
