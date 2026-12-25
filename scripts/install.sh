#!/usr/bin/env bash
# One-line installer for Poke Companion on macOS (Apple Silicon & Intel).
# Usage: curl -fsSL https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.sh | sh
set -euo pipefail

REPO="${POKE_REPO:-locbq/poke-companion}"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "This installer script is for macOS. On Windows, run:" >&2
  echo "  irm https://raw.githubusercontent.com/${REPO}/master/scripts/install.ps1 | iex" >&2
  echo "Or build from source with: cargo install --git https://github.com/${REPO}" >&2
  exit 1
fi

RAW_ARCH="$(uname -m)"
case "$RAW_ARCH" in
  arm64|aarch64) ARCH="arm64" ;;
  x86_64) ARCH="x64" ;;
  *)
    echo "Unsupported macOS architecture: $RAW_ARCH" >&2
    exit 1
    ;;
esac

echo "==> Finding latest Poke Companion release from github.com/${REPO}..."
API_URL="https://api.github.com/repos/${REPO}/releases/latest"
TAG="$(curl -fsSL "$API_URL" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"

if [[ -z "$TAG" ]]; then
  echo "Could not determine the latest release tag from ${API_URL}." >&2
  echo "Visit https://github.com/${REPO}/releases to download manually." >&2
  exit 1
fi

ARCHIVE="PokeCompanion-${TAG}-macos-${ARCH}.tar.gz"
DOWNLOAD_URL="https://github.com/${REPO}/releases/download/${TAG}/${ARCHIVE}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "==> Downloading ${ARCHIVE} (${TAG})..."
curl -fsSL -o "${TMP_DIR}/${ARCHIVE}" "$DOWNLOAD_URL"
tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR"

if [[ -w "/Applications" ]]; then
  APP_DIR="/Applications"
else
  APP_DIR="$HOME/Applications"
  mkdir -p "$APP_DIR"
fi

DEST_APP="${APP_DIR}/PokeCompanion.app"
echo "==> Installing PokeCompanion.app to ${DEST_APP}..."
rm -rf "$DEST_APP"
mv "${TMP_DIR}/PokeCompanion.app" "$DEST_APP"

# Clear unsigned Gatekeeper quarantine attribute so Finder/Spotlight opens it cleanly
xattr -dr com.apple.quarantine "$DEST_APP" 2>/dev/null || true

# Link CLI binaries (`poke` & `poke-gui`) onto PATH
if [[ -w "/usr/local/bin" ]]; then
  BIN_DIR="/usr/local/bin"
else
  BIN_DIR="$HOME/.local/bin"
  mkdir -p "$BIN_DIR"
fi

ln -sf "${DEST_APP}/Contents/MacOS/poke" "${BIN_DIR}/poke"
ln -sf "${DEST_APP}/Contents/MacOS/poke-gui" "${BIN_DIR}/poke-gui"

echo ""
echo "Installed Poke Companion ${TAG}!"
echo "  App : ${DEST_APP}"
echo "  CLI : ${BIN_DIR}/poke"
if [[ ":${PATH}:" != *":${BIN_DIR}:"* ]]; then
  echo ""
  echo "Note: Add ${BIN_DIR} to your PATH to use the 'poke' command in terminal:"
  echo "  export PATH=\"${BIN_DIR}:\$PATH\""
fi
echo ""
echo "Launch now:"
echo "  open \"${DEST_APP}\""
echo "  # or from terminal: poke"
