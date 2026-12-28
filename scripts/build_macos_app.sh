#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="PokeCompanion"
TARGET_TRIPLE=""
DMG_OUT=""
TARBALL_OUT=""
STAGE_DIR=""

cleanup_dmg_stage() {
  if [[ -n "${STAGE_DIR:-}" && -d "$STAGE_DIR" ]]; then
    rm -rf "$STAGE_DIR"
    STAGE_DIR=""
  fi
}
trap cleanup_dmg_stage EXIT
trap 'cleanup_dmg_stage; exit 130' INT
trap 'cleanup_dmg_stage; exit 143' TERM

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      TARGET_TRIPLE="$2"
      shift 2
      ;;
    --dmg)
      DMG_OUT="$2"
      shift 2
      ;;
    --tarball)
      TARBALL_OUT="$2"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 [--target <triple>] [--dmg <path.dmg>] [--tarball <path.tar.gz>]" >&2
      exit 1
      ;;
  esac
done

# Read canonical version from Cargo.toml so Info.plist never drifts
VERSION="$(python3 - "$ROOT_DIR/Cargo.toml" <<'PY'
import pathlib, re, sys

cargo_toml = pathlib.Path(sys.argv[1])
text = cargo_toml.read_text(encoding="utf-8")
try:
    import tomllib  # Python 3.11+
except ImportError:
    tomllib = None

version = None
if tomllib is not None:
    data = tomllib.loads(text)
    pkg = data.get("package")
    if isinstance(pkg, dict) and isinstance(pkg.get("version"), str) and pkg["version"].strip():
        version = pkg["version"].strip()
else:
    in_package = False
    for line in text.splitlines():
        stripped = line.strip()
        sec = re.match(r"^\[([^\]]+)\]", stripped)
        if sec:
            in_package = sec.group(1).strip() == "package"
            continue
        if in_package:
            m = re.match(r'^version\s*=\s*"([^"]+)"', stripped)
            if m and m.group(1).strip():
                version = m.group(1).strip()
                break

if not version:
    sys.stderr.write(f"Failed to parse [package].version from {cargo_toml}\n")
    sys.exit(1)
print(version)
PY
)"
if [[ -z "$VERSION" ]]; then
  echo "Failed to parse package version from $ROOT_DIR/Cargo.toml" >&2
  exit 1
fi

CARGO_FLAGS=(--release --locked)
if [[ "${POKE_OFFLINE:-0}" == "1" ]]; then
  CARGO_FLAGS+=(--offline)
fi
if [[ "${POKE_TIMINGS:-0}" == "1" ]]; then
  CARGO_FLAGS+=(--timings)
fi
if [[ -n "$TARGET_TRIPLE" ]]; then
  CARGO_FLAGS+=(--target "$TARGET_TRIPLE")
  BIN_DIR="$ROOT_DIR/target/$TARGET_TRIPLE/release"
else
  BIN_DIR="$ROOT_DIR/target/release"
fi

BUNDLE_DIR="$ROOT_DIR/dist/${APP_NAME}.app"

echo "==> Building release binary --bin poke (v${VERSION}${TARGET_TRIPLE:+, target=${TARGET_TRIPLE}})..."
MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-12.0}" \
  cargo build "${CARGO_FLAGS[@]}" --bin poke --manifest-path "$ROOT_DIR/Cargo.toml"

echo "==> Assembling ${BUNDLE_DIR}..."
rm -rf "$BUNDLE_DIR"
mkdir -p "$BUNDLE_DIR/Contents/MacOS" "$BUNDLE_DIR/Contents/Resources"

cp "$BIN_DIR/poke" "$BUNDLE_DIR/Contents/MacOS/poke"
chmod +x "$BUNDLE_DIR/Contents/MacOS/poke"
# Compatibility relative alias so existing /usr/local/bin/poke-gui links and sibling lookups
# work without shipping a duplicate ~12 MB executable.
ln -s poke "$BUNDLE_DIR/Contents/MacOS/poke-gui"

if [[ ! -f "$BUNDLE_DIR/Contents/MacOS/poke" || -L "$BUNDLE_DIR/Contents/MacOS/poke" ]]; then
  echo "Expected real executable at $BUNDLE_DIR/Contents/MacOS/poke" >&2
  exit 1
fi
if [[ ! -L "$BUNDLE_DIR/Contents/MacOS/poke-gui" || "$(readlink "$BUNDLE_DIR/Contents/MacOS/poke-gui")" != "poke" ]]; then
  echo "Expected relative symlink poke-gui -> poke in $BUNDLE_DIR/Contents/MacOS" >&2
  exit 1
fi

# Generate crisp Poké Ball AppIcon.icns directly in pure Python stdlib (no Pillow or iconutil required)
if command -v python3 >/dev/null 2>&1; then
  python3 - "$BUNDLE_DIR/Contents/Resources/AppIcon.icns" <<'PY'
import math, struct, sys, zlib

out_path = sys.argv[1]

def encode_png(width, height, rgba):
    def chunk(tag, data):
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )
    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)
        raw.extend(rgba[y * stride : (y + 1) * stride])
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + chunk(b"IEND", b"")
    )

def render_pokeball(size):
    buf = bytearray(size * size * 4)
    c = (size - 1) * 0.5
    r_outer = size * 0.45
    r_border = size * 0.37
    r_btn_out = size * 0.165
    r_btn_in = size * 0.095
    band_half = max(1.0, size * 0.065)
    for y in range(size):
        dy = y - c
        row = y * size * 4
        for x in range(size):
            dx = x - c
            d = math.hypot(dx, dy)
            if d > r_outer:
                continue
            if d > r_border or abs(dy) <= band_half or (r_btn_in < d <= r_btn_out):
                col = (24, 28, 38, 255)
            elif d <= r_btn_in:
                col = (250, 252, 255, 255)
            elif dy < 0:
                col = (255, 118, 108, 255) if (dx < -size * 0.06 and dy < -size * 0.12) else (236, 56, 62, 255)
            else:
                col = (246, 249, 255, 255)
            idx = row + x * 4
            buf[idx : idx + 4] = bytes(col)
    return buf

pngs = {sz: encode_png(sz, sz, render_pokeball(sz)) for sz in (16, 32, 64, 128, 256, 512)}
chunks = [
    (b"icp4", pngs[16]),
    (b"ic11", pngs[32]),
    (b"ic12", pngs[64]),
    (b"ic07", pngs[128]),
    (b"ic08", pngs[256]),
    (b"ic13", pngs[256]),
    (b"ic09", pngs[512]),
    (b"ic14", pngs[512]),
]
body = b"".join(tag + struct.pack(">I", len(data) + 8) + data for tag, data in chunks)
with open(out_path, "wb") as f:
    f.write(b"icns" + struct.pack(">I", len(body) + 8) + body)
PY
fi

cat > "$BUNDLE_DIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Poke Companion</string>
    <key>CFBundleExecutable</key>
    <string>poke</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>com.pokecli.companion</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>PokeCompanion</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST

# Ad-hoc sign AFTER creating the relative symlink so Apple Silicon macOS runs the bundle cleanly
if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$BUNDLE_DIR"
  codesign --verify --deep --strict "$BUNDLE_DIR"
fi

if [[ -n "$DMG_OUT" ]]; then
  echo "==> Creating DMG installer at ${DMG_OUT}..."
  mkdir -p "$(dirname "$DMG_OUT")"
  STAGE_DIR="$(mktemp -d /tmp/poke-dmg.XXXXXX)"
  cp -PR "$BUNDLE_DIR" "$STAGE_DIR/${APP_NAME}.app"
  if [[ ! -L "$STAGE_DIR/${APP_NAME}.app/Contents/MacOS/poke-gui" || "$(readlink "$STAGE_DIR/${APP_NAME}.app/Contents/MacOS/poke-gui")" != "poke" ]]; then
    echo "DMG staging failed to preserve relative poke-gui -> poke symlink" >&2
    rm -rf "$STAGE_DIR"
    exit 1
  fi
  ln -s /Applications "$STAGE_DIR/Applications"
  rm -f "$DMG_OUT"
  hdiutil create \
    -volname "Poke Companion v${VERSION}" \
    -srcfolder "$STAGE_DIR" \
    -ov \
    -format UDZO \
    "$DMG_OUT"
  cleanup_dmg_stage
fi

if [[ -n "$TARBALL_OUT" ]]; then
  echo "==> Creating tar.gz archive at ${TARBALL_OUT}..."
  mkdir -p "$(dirname "$TARBALL_OUT")"
  tar -czf "$TARBALL_OUT" -C "$ROOT_DIR/dist" "${APP_NAME}.app"
  if command -v python3 >/dev/null 2>&1; then
    python3 - "$TARBALL_OUT" "${APP_NAME}.app" <<'PY'
import sys, tarfile
tar_path, app = sys.argv[1], sys.argv[2]
with tarfile.open(tar_path, "r:gz") as tf:
    members = {m.name.lstrip("./"): m for m in tf.getmembers()}
poke = members.get(f"{app}/Contents/MacOS/poke")
gui = members.get(f"{app}/Contents/MacOS/poke-gui")
assert poke is not None and poke.isfile(), f"Expected regular poke binary in {tar_path}"
assert gui is not None and gui.issym() and gui.linkname == "poke", (
    f"Expected relative symlink poke-gui -> poke in {tar_path}, got {gui}"
)
PY
  fi
fi

echo "==> Done! Launch with: open \"$BUNDLE_DIR\""
