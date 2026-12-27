#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"

fail() {
  echo
  echo "Build stopped: $1"
  echo
  read -r -p "Press Return to close this window..." _ || true
  exit 1
}

if [[ "$(uname -s)" != "Darwin" ]]; then
  fail "This builder must be run on macOS."
fi

ARCH="$(uname -m)"
if [[ "$ARCH" != "arm64" ]]; then
  fail "This package is intended for Apple Silicon (arm64); this Mac reports '$ARCH'."
fi

if ! xcode-select -p >/dev/null 2>&1; then
  echo "The Xcode Command Line Tools are required for the macOS linker."
  echo "Requesting their installation now. After installation, run this script again."
  xcode-select --install || true
  fail "Install the Xcode Command Line Tools, then rerun this builder."
fi

if [[ -f "$HOME/.cargo/env" ]]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

if ! command -v rustup >/dev/null 2>&1; then
  command -v curl >/dev/null 2>&1 || fail "curl is required to install Rust."
  echo "Installing the official Rust toolchain manager (rustup)..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

export PATH="$HOME/.cargo/bin:$PATH"
echo "Ensuring the stable Rust toolchain and Apple Silicon target are installed..."
rustup toolchain install stable --profile minimal
rustup target add aarch64-apple-darwin --toolchain stable

echo
echo "Resolving dependencies and running the Rust test suite..."
# Do not use --locked: Cargo.toml contains the macOS GUI and Basis Universal
# dependencies added after the original lockfile was created. Cargo refreshes
# Cargo.lock from the manifest on this first build.
cargo +stable test

echo
echo "Building MSFS2XP for Apple Silicon..."
cargo +stable build --release --target aarch64-apple-darwin

BIN="$ROOT/target/aarch64-apple-darwin/release/msfs2xp"
[[ -f "$BIN" ]] || fail "Cargo did not produce the msfs2xp executable."

mkdir -p "$ROOT/dist"
install -m 755 "$BIN" "$ROOT/dist/msfs2xp"

APP="$ROOT/dist/MSFS2XP.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m 755 "$BIN" "$APP/Contents/MacOS/msfs2xp"
cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>MSFS2XP</string>
  <key>CFBundleDisplayName</key><string>MSFS2XP</string>
  <key>CFBundleIdentifier</key><string>com.xplanebros.msfs2xp</string>
  <key>CFBundleVersion</key><string>0.7.109</string>
  <key>CFBundleShortVersionString</key><string>0.7.109</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>msfs2xp</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
</dict>
</plist>
PLIST

# Ad-hoc signing marks the bundle as a coherent local app. It is not a
# Developer ID signature and does not provide Gatekeeper notarization.
if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || true
fi

if ! file "$ROOT/dist/msfs2xp" | grep -q 'Mach-O.*arm64'; then
  fail "The output did not identify as an arm64 Mach-O executable."
fi
"$ROOT/dist/msfs2xp" --help >/dev/null

cat > "$ROOT/dist/README.txt" <<'TXT'
MSFS2XP 0.7.78 for Apple Silicon

Graphical application:
  Open MSFS2XP.app

Command-line executable:
  ./msfs2xp --help
  ./msfs2xp convert "/path/to/MSFS package" -o "/path/to/X-Plane 12/Custom Scenery"

The app provides Convert, Textures, Validate and Inspect tabs. The Preview
feature is not implemented in the original converter source and is shown as
unavailable in the interface.

The Convert tab defaults to ATC taxi-network generation and pavement unions.
Its detail-first profile restores the finest large-building LOD close to the
aircraft and enables normal maps. Both preserve more detail but use additional
triangles/video memory; turn them off for performance. The 250,000-triangle
budget selects lighter LODs farther away where the source provides them.
Ground texture size has a separate cap; raise it to 8192 for supported
high-resolution source artwork, at higher video-memory cost.
Conversion logs now identify missing/unreadable model textures and report
when normal maps were enabled but none were available. Texture decode errors
include the target filename and reason; verbose logs show glTF baseColorFactor
RGBA tints applied to terminal materials. See msfs2xp-objects.json for the
complete missing-texture list.

KTX2 support includes direct Vulkan BC and ASTC LDR formats, 16-bit RGBA,
and Basis Universal ETC1S/UASTC/XUASTC LDR transcoding. ZLIB and vendor-specific
supercompression (including scheme 65536), proprietary KTX2P containers, and
HDR-to-LDR conversion are not supported.

The app is locally ad-hoc signed, not Developer ID signed or notarized. On a
Mac with stricter Gatekeeper settings, Control-click MSFS2XP.app and choose
Open the first time.

The Rust compiler is not needed to run the app after this build completes.
TXT

echo
echo "Build complete."
echo "Graphical app: $APP"
echo "CLI executable: $ROOT/dist/msfs2xp"
file "$ROOT/dist/msfs2xp"
echo
echo "Open the app with: open \"$APP\""
echo
read -r -p "Press Return to close this window..." _ || true
