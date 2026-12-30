#!/bin/sh
# One-line installer for Poke Companion on macOS (Apple Silicon & Intel).
# Usage: curl -fsSL https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.sh | sh
set -eu

REPO="${POKE_REPO:-locbq/poke-companion}"

if [ "${POKE_SKIP_OS_CHECK:-0}" != "1" ] && [ "$(uname -s)" != "Darwin" ]; then
  echo "This installer script is for macOS. On Windows, run:" >&2
  echo "  irm https://raw.githubusercontent.com/${REPO}/master/scripts/install.ps1 | iex" >&2
  echo "Or build from source with: cargo install --git https://github.com/${REPO}" >&2
  exit 1
fi

if [ -n "${POKE_ARCH:-}" ]; then
  ARCH="${POKE_ARCH}"
else
  RAW_ARCH="$(uname -m)"
  case "$RAW_ARCH" in
    arm64|aarch64) ARCH="arm64" ;;
    x86_64) ARCH="x64" ;;
    *)
      echo "Unsupported macOS architecture: $RAW_ARCH" >&2
      exit 1
      ;;
  esac
fi

if [ -n "${POKE_TAG:-}" ]; then
  TAG="${POKE_TAG}"
else
  echo "==> Finding latest Poke Companion release from github.com/${REPO}..."
  API_URL="https://api.github.com/repos/${REPO}/releases/latest"
  RELEASE_JSON="$(curl -fsSL "$API_URL")"
  TAG="$(printf '%s\n' "$RELEASE_JSON" | tr ',' '\n' | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
fi

if [ -z "$TAG" ]; then
  echo "Could not determine the latest release tag." >&2
  echo "Visit https://github.com/${REPO}/releases to download manually." >&2
  exit 1
fi

NL='
'
case "$TAG" in
  *"$NL"*)
    echo "Invalid release tag '${TAG}': expected SemVer tag matching vX.Y.Z." >&2
    exit 1
    ;;
esac
if ! printf '%s\n' "$TAG" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'; then
  echo "Invalid release tag '${TAG}': expected SemVer tag matching vX.Y.Z." >&2
  exit 1
fi

ARCHIVE="PokeCompanion-${TAG}-macos-${ARCH}.tar.gz"
BASE_URL="${POKE_DOWNLOAD_BASE_URL:-https://github.com/${REPO}/releases/download/${TAG}}"
DOWNLOAD_URL="${BASE_URL}/${ARCHIVE}"
CHECKSUMS_URL="${BASE_URL}/SHA256SUMS.txt"

if [ -n "${POKE_APP_DIR:-}" ]; then
  APP_DIR="${POKE_APP_DIR}"
  mkdir -p "$APP_DIR"
elif [ -w "/Applications" ]; then
  APP_DIR="/Applications"
else
  APP_DIR="$HOME/Applications"
  mkdir -p "$APP_DIR"
fi

if [ -n "${POKE_BIN_DIR:-}" ]; then
  BIN_DIR="${POKE_BIN_DIR}"
  mkdir -p "$BIN_DIR"
elif [ -w "/usr/local/bin" ]; then
  BIN_DIR="/usr/local/bin"
else
  BIN_DIR="$HOME/.local/bin"
  mkdir -p "$BIN_DIR"
fi

# Stage on the installation volume so swapping into DEST_APP is an atomic same-volume rename.
STAGE_DIR="$(mktemp -d "${APP_DIR}/.poke-install.XXXXXX")"
DEST_APP="${APP_DIR}/PokeCompanion.app"
BACKUP_APP="${STAGE_DIR}/PokeCompanion.app.prev"
SWAPPED=0
LINK_STAGE=""
APP_MOVED=0

check_link() {
  path="$BIN_DIR/$1"
  target="$DEST_APP/Contents/MacOS/$1"
  if [ -L "$path" ] && [ "$(readlink "$path")" = "$target" ]; then
    return 0
  fi
  if [ -e "$path" ] || [ -L "$path" ]; then
    echo "Preserving existing command $path. Set POKE_BIN_DIR to a different directory." >&2
    exit 1
  fi
}

cleanup() {
  if [ -n "$LINK_STAGE" ]; then
    if [ "$SWAPPED" -eq 0 ]; then
      for name in poke poke-gui; do
        if [ -f "$LINK_STAGE/$name.created" ] && [ -L "$BIN_DIR/$name" ] &&
           [ "$(readlink "$BIN_DIR/$name")" = "$DEST_APP/Contents/MacOS/$name" ]; then
          rm -f "$BIN_DIR/$name" || true
        fi
      done
    fi
    rm -rf "$LINK_STAGE"
  fi
  if [ "$APP_MOVED" -eq 1 ] && [ "$SWAPPED" -eq 0 ]; then
    mv "$DEST_APP" "$STAGED_APP" 2>/dev/null || true
  fi
  if [ "$SWAPPED" -eq 0 ] && { [ -e "$BACKUP_APP" ] || [ -L "$BACKUP_APP" ]; }; then
    if [ ! -e "$DEST_APP" ] && [ ! -L "$DEST_APP" ]; then
      mv "$BACKUP_APP" "$DEST_APP" 2>/dev/null || true
    fi
  fi
  if [ "$SWAPPED" -eq 0 ] && { [ -e "$BACKUP_APP" ] || [ -L "$BACKUP_APP" ]; }; then
    echo "Warning: Could not automatically restore previous installation to ${DEST_APP}." >&2
    echo "Your previous installation has been preserved at: ${BACKUP_APP}" >&2
    return
  fi
  if [ -n "${STAGE_DIR:-}" ] && [ -d "$STAGE_DIR" ]; then
    rm -rf "$STAGE_DIR"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

check_link poke
check_link poke-gui
LINK_STAGE="$(mktemp -d "$BIN_DIR/.poke-links.XXXXXX")"
for name in poke poke-gui; do
  ln -s "$DEST_APP/Contents/MacOS/$name" "$LINK_STAGE/$name"
done

compute_sha256() {
  if command -v shasum >/dev/null 2>&1; then
    sha_out="$(shasum -a 256 "$1")"
  elif command -v sha256sum >/dev/null 2>&1; then
    sha_out="$(sha256sum "$1")"
  else
    echo "Neither shasum nor sha256sum is available to verify package checksums." >&2
    exit 1
  fi
  printf '%s\n' "$sha_out" | awk '{print tolower($1)}'
}

echo "==> Downloading ${ARCHIVE} and SHA256SUMS.txt (${TAG})..."
curl -fsSL -o "${STAGE_DIR}/${ARCHIVE}" "$DOWNLOAD_URL"
curl -fsSL -o "${STAGE_DIR}/SHA256SUMS.txt" "$CHECKSUMS_URL"

# Require EXACTLY ONE matching entry in SHA256SUMS.txt for the chosen archive filename.
CR="$(printf '\r')"
MATCH_COUNT=0
EXPECTED_SHA=""
while IFS= read -r line || [ -n "$line" ]; do
  line="${line%"$CR"}"
  [ -z "$line" ] && continue
  hash_part="$(printf '%s\n' "$line" | awk '{print tolower($1)}')"
  file_part="$(printf '%s\n' "$line" | sed -E 's/^[^[:space:]]+[[:space:]]+\*?//')"
  if [ "$file_part" = "$ARCHIVE" ]; then
    MATCH_COUNT=$((MATCH_COUNT + 1))
    EXPECTED_SHA="$hash_part"
  fi
done < "${STAGE_DIR}/SHA256SUMS.txt"

if [ "$MATCH_COUNT" -ne 1 ]; then
  echo "Checksum verification failed: expected exactly 1 entry for '${ARCHIVE}' in SHA256SUMS.txt, found ${MATCH_COUNT}." >&2
  exit 1
fi
if ! printf '%s\n' "$EXPECTED_SHA" | grep -Eq '^[0-9a-f]{64}$'; then
  echo "Checksum verification failed: invalid SHA-256 digest '${EXPECTED_SHA}' for '${ARCHIVE}'." >&2
  exit 1
fi

ACTUAL_SHA="$(compute_sha256 "${STAGE_DIR}/${ARCHIVE}")"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  echo "SHA-256 mismatch for ${ARCHIVE}!" >&2
  echo "  Expected: ${EXPECTED_SHA}" >&2
  echo "  Actual  : ${ACTUAL_SHA}" >&2
  exit 1
fi
echo "==> Verified SHA-256 checksum for ${ARCHIVE}."

mkdir -p "${STAGE_DIR}/extract"
tar -xzf "${STAGE_DIR}/${ARCHIVE}" -C "${STAGE_DIR}/extract"

STAGED_APP="${STAGE_DIR}/extract/PokeCompanion.app"
if [ ! -d "$STAGED_APP" ]; then
  echo "Extracted archive does not contain PokeCompanion.app." >&2
  exit 1
fi
if [ ! -f "${STAGED_APP}/Contents/MacOS/poke" ] || [ -L "${STAGED_APP}/Contents/MacOS/poke" ] || [ ! -x "${STAGED_APP}/Contents/MacOS/poke" ]; then
  echo "Staged bundle is missing a valid executable at Contents/MacOS/poke." >&2
  exit 1
fi
if [ ! -x "${STAGED_APP}/Contents/MacOS/poke-gui" ]; then
  echo "Staged bundle is missing an executable Contents/MacOS/poke-gui." >&2
  exit 1
fi
if [ ! -f "${STAGED_APP}/Contents/Info.plist" ]; then
  echo "Staged bundle is missing Contents/Info.plist." >&2
  exit 1
fi

echo "==> Installing PokeCompanion.app to ${DEST_APP} (with rollback protection)..."
if [ -e "$DEST_APP" ] || [ -L "$DEST_APP" ]; then
  mv "$DEST_APP" "$BACKUP_APP"
fi

if [ "${POKE_TEST_FAIL_AFTER_BACKUP:-0}" = "1" ]; then
  echo "Simulated interruption during swap." >&2
  exit 1
fi

if ! mv "$STAGED_APP" "$DEST_APP"; then
  echo "Failed to move staged bundle into ${DEST_APP}; restoring previous installation..." >&2
  if [ -e "$BACKUP_APP" ] || [ -L "$BACKUP_APP" ]; then
    if ! mv "$BACKUP_APP" "$DEST_APP"; then
      echo "Failed to restore previous installation; preserved at: ${BACKUP_APP}" >&2
    fi
  fi
  exit 1
fi

APP_MOVED=1
for name in poke poke-gui; do
  check_link "$name"
  if [ "$name" = poke-gui ] && [ "${POKE_TEST_FAIL_SECOND_LINK:-0}" = 1 ]; then
    echo "Simulated second link failure." >&2
    exit 1
  fi
  # Existing links to this exact bundle remain valid after the app swap.
  if [ ! -L "$BIN_DIR/$name" ]; then
    mv -n "$LINK_STAGE/$name" "$BIN_DIR/$name"
    if [ -L "$LINK_STAGE/$name" ]; then
      echo "Command destination changed during installation." >&2
      exit 1
    fi
    touch "$LINK_STAGE/$name.created"
  fi
  check_link "$name"
  if [ ! -x "$BIN_DIR/$name" ]; then
    echo "Post-swap verification failed for $name." >&2
    exit 1
  fi
done
SWAPPED=1

echo ""
echo "Installed Poke Companion ${TAG}!"
echo "  App : ${DEST_APP}"
echo "  CLI : ${BIN_DIR}/poke"
case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *)
    echo ""
    echo "Note: Add ${BIN_DIR} to your PATH to use the 'poke' command in terminal:"
    echo "  export PATH=\"${BIN_DIR}:\$PATH\""
    ;;
esac
echo ""
echo "macOS Gatekeeper note: This installer preserves macOS trust checks and does not strip quarantine attributes."
echo "If macOS prompts on first launch for an unnotarized build, approve PokeCompanion.app via System Settings -> Privacy & Security -> Open Anyway."
echo ""
echo "Launch now:"
echo "  open \"${DEST_APP}\""
echo "  # or from terminal: poke"
