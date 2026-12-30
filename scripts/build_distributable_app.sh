#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

APP_NAME="SpongeBob SquarePants Typing"
OUT_DIR="$ROOT_DIR/dist/github-release"
BUNDLE_DIR="$OUT_DIR/${APP_NAME}.app"
DMG_PATH="$OUT_DIR/SpongeBob-Typing-Recomp-Universal.dmg"
MACOS_DIR="$BUNDLE_DIR/Contents/MacOS"
HELPERS_DIR="$BUNDLE_DIR/Contents/Helpers"
RES_DIR="$BUNDLE_DIR/Contents/Resources"

BUILD_DMG=1
CMDE_CLI_PATH="${CMDE_CLI_PATH:-}"
CARGO_FLAGS=()
if [ "${CARGO_OFFLINE:-0}" = "1" ]; then
    CARGO_FLAGS+=(--offline)
fi

for arg in "$@"; do
    case "$arg" in
        --no-dmg) BUILD_DMG=0 ;;
        --dmg) BUILD_DMG=1 ;;
        --offline) CARGO_FLAGS+=(--offline) ;;
        --cmde-cli=*) CMDE_CLI_PATH="${arg#--cmde-cli=}" ;;
    esac
done

# Locate Universal 2 cmde-cli helper (zero external runtime deps)
if [ -z "$CMDE_CLI_PATH" ]; then
    for candidate in \
        "$ROOT_DIR/vendor/cmde-cli" \
        "$HOME/Projects/CMDE/build/CMDE.app/Contents/MacOS/cmde-cli" \
        "/Applications/CMDE.app/Contents/MacOS/cmde-cli"; do
        if [ -f "$candidate" ]; then
            CMDE_CLI_PATH="$candidate"
            break
        fi
    done
fi

if [ -z "$CMDE_CLI_PATH" ] || [ ! -f "$CMDE_CLI_PATH" ]; then
    echo "ERROR: Could not locate Universal cmde-cli binary." >&2
    echo "Pass --cmde-cli=/path/to/cmde-cli or copy it to vendor/cmde-cli." >&2
    exit 1
fi

echo "==> Building GitHub-distributable spt-app (Cranelift JIT, zero game assets)..."
echo "    x86_64-apple-darwin (release)..."
cargo build ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --release -p spt-app --target x86_64-apple-darwin

echo "    aarch64-apple-darwin (release)..."
cargo build ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --release -p spt-app --target aarch64-apple-darwin

echo "==> Creating Universal 2 .app bundle at $BUNDLE_DIR..."
rm -rf "$BUNDLE_DIR"
mkdir -p "$MACOS_DIR" "$HELPERS_DIR" "$RES_DIR"

lipo -create \
    "target/x86_64-apple-darwin/release/spongebob-typing" \
    "target/aarch64-apple-darwin/release/spongebob-typing" \
    -output "$MACOS_DIR/spongebob-typing"
chmod +x "$MACOS_DIR/spongebob-typing"

echo "==> Embedding Universal cmde-cli helper from $CMDE_CLI_PATH..."
cp "$CMDE_CLI_PATH" "$HELPERS_DIR/cmde-cli"
chmod +x "$HELPERS_DIR/cmde-cli"
if [ -f "$ROOT_DIR/LICENSE" ]; then
    cp "$ROOT_DIR/LICENSE" "$RES_DIR/LICENSE.txt"
fi

echo "==> Compiling multi-resolution AppIcon.icns from Resources/AppIcon.png..."
if [ -f "$ROOT_DIR/Resources/AppIcon.png" ]; then
    ICONSET_DIR="/tmp/spt-iconset-$$"
    rm -rf "$ICONSET_DIR"
    mkdir -p "$ICONSET_DIR"
    for spec in \
        "16:icp4" \
        "32:ic11" \
        "32:icp5" \
        "64:ic12" \
        "128:ic07" \
        "256:ic13" \
        "256:ic08" \
        "512:ic14" \
        "512:ic09" \
        "1024:ic10"; do
        px="${spec%%:*}"
        tag="${spec#*:}"
        sips -z "$px" "$px" "$ROOT_DIR/Resources/AppIcon.png" --out "$ICONSET_DIR/${tag}.png" >/dev/null
    done
    python3 - "$ICONSET_DIR" "$RES_DIR/AppIcon.icns" <<'PY'
import os, struct, sys
src_dir, out_path = sys.argv[1], sys.argv[2]
tags = ["icp4", "ic11", "icp5", "ic12", "ic07", "ic13", "ic08", "ic14", "ic09", "ic10"]
chunks = bytearray()
for tag in tags:
    png = open(os.path.join(src_dir, f"{tag}.png"), "rb").read()
    chunks.extend(tag.encode("ascii"))
    chunks.extend(struct.pack(">I", 8 + len(png)))
    chunks.extend(png)
icns = b"icns" + struct.pack(">I", 8 + len(chunks)) + chunks
open(out_path, "wb").write(icns)
print(f"    Compiled AppIcon.icns ({len(icns)} bytes, 10 Retina sizes 16x16..1024x1024)")
PY
    rm -rf "$ICONSET_DIR"
    file "$RES_DIR/AppIcon.icns"
else
    echo "WARNING: Resources/AppIcon.png not found; skipping icon generation." >&2
fi

cat > "$BUNDLE_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>SpongeBob SquarePants Typing</string>
    <key>CFBundleExecutable</key>
    <string>spongebob-typing</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.spongebob-typing-recomp</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>SpongeBob SquarePants Typing</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST

xattr -cr "$BUNDLE_DIR"

echo "==> Ad-hoc code signing bundle (including embedded cmde-cli helper)..."
codesign --force --sign - "$HELPERS_DIR/cmde-cli"
codesign --force --deep --sign - "$BUNDLE_DIR"

echo "==> Verifying Universal 2 architectures & signature:"
lipo -info "$MACOS_DIR/spongebob-typing"
lipo -info "$HELPERS_DIR/cmde-cli"
codesign --verify --deep --strict "$BUNDLE_DIR"
du -sh "$BUNDLE_DIR"

if [ "$BUILD_DMG" -eq 1 ]; then
    echo "==> Packaging GitHub-distributable DMG at $DMG_PATH..."
    DMG_STAGE="$(mktemp -d "${TMPDIR:-/tmp}/spt-dist-dmg.XXXXXX")"
    trap 'rm -rf "$DMG_STAGE"' EXIT
    cp -a "$BUNDLE_DIR" "$DMG_STAGE/${APP_NAME}.app"
    ln -s /Applications "$DMG_STAGE/Applications"
    rm -f "$DMG_PATH"
    hdiutil create \
        -volname "$APP_NAME" \
        -srcfolder "$DMG_STAGE" \
        -ov \
        -format UDZO \
        "$DMG_PATH"
    shasum -a 256 "$DMG_PATH" > "${DMG_PATH}.sha256"
    ls -lh "$DMG_PATH" "${DMG_PATH}.sha256"
fi

echo "==> Done! Zero copyrighted assets bundled."
echo "    App: $BUNDLE_DIR"
if [ "$BUILD_DMG" -eq 1 ]; then
    echo "    DMG: $DMG_PATH"
fi
