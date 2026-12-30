#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

APP_NAME="SpongeBob SquarePants Typing"
BUNDLE_DIR="$ROOT_DIR/dist/${APP_NAME}.app"
DMG_PATH="$ROOT_DIR/dist/${APP_NAME}.dmg"
MACOS_DIR="$BUNDLE_DIR/Contents/MacOS"
RES_DIR="$BUNDLE_DIR/Contents/Resources"
SPT_BIN="SpongeBob Typing/HD/SpongeBob SquarePants Typing/mac/SPT"

BUNDLE_ASSETS=1
BUILD_DMG=1
for arg in "$@"; do
    case "$arg" in
        --no-assets) BUNDLE_ASSETS=0 ;;
        --no-dmg) BUILD_DMG=0 ;;
        --bundle-assets) BUNDLE_ASSETS=1 ;;
        --dmg) BUILD_DMG=1 ;;
    esac
done

echo "==> Building x86_64-apple-darwin (release)..."
cargo build --offline --release -p spt-app --target x86_64-apple-darwin

echo "==> Building aarch64-apple-darwin (release)..."
cargo build --offline --release -p spt-app --target aarch64-apple-darwin

echo "==> Creating Universal .app bundle at $BUNDLE_DIR..."
rm -rf "$BUNDLE_DIR"
mkdir -p "$MACOS_DIR" "$RES_DIR"

lipo -create \
    "target/x86_64-apple-darwin/release/spongebob-typing" \
    "target/aarch64-apple-darwin/release/spongebob-typing" \
    -output "$MACOS_DIR/spongebob-typing"
chmod +x "$MACOS_DIR/spongebob-typing"

# Extract authentic 'icns' (ID 128) icon from SPT's macOS resource fork if present
if [ -f "${SPT_BIN}/..namedfork/rsrc" ]; then
    python3 - "${SPT_BIN}/..namedfork/rsrc" "$RES_DIR/AppIcon.icns" <<'PY'
import struct, sys
rsrc_path, out_path = sys.argv[1], sys.argv[2]
buf = open(rsrc_path, "rb").read()
data_off, map_off, _, _ = struct.unpack_from(">IIII", buf, 0)
tl_rel, _ = struct.unpack_from(">HH", buf, map_off + 24)
tl_base = map_off + tl_rel
num_types = struct.unpack_from(">H", buf, tl_base)[0] + 1
for t in range(num_types):
    rtype, cnt_m1, ref_off = struct.unpack_from(">4sHH", buf, tl_base + 2 + t * 8)
    if rtype == b"icns":
        for r in range(cnt_m1 + 1):
            rid, _, aoff, _ = struct.unpack_from(">hhII", buf, tl_base + ref_off + r * 12)
            dpos = data_off + (aoff & 0xFFFFFF)
            rlen = struct.unpack_from(">I", buf, dpos)[0]
            open(out_path, "wb").write(buf[dpos + 4 : dpos + 4 + rlen])
            print(f"    Extracted AppIcon.icns ({rlen} bytes, resource ID {rid})")
            sys.exit(0)
PY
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
    <string>com.local.spongebob-typing-recomp</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>SpongeBob SquarePants Typing</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST

if [ "$BUNDLE_ASSETS" -eq 1 ]; then
    echo "==> Embedding game assets (HD + data) into Contents/Resources/ for self-contained .app..."
    ASSET_DST="$RES_DIR/SpongeBob Typing"
    mkdir -p "$ASSET_DST"
    # Copy only runtime game data (excludes obsolete OS 9 Acrobat/CarbonLib/Norton installers)
    cp -R "SpongeBob Typing/HD" "$ASSET_DST/HD"
    cp -R "SpongeBob Typing/data" "$ASSET_DST/data"
    if [ -f "SpongeBob Typing/User's Guide.pdf" ]; then
        cp "SpongeBob Typing/User's Guide.pdf" "$ASSET_DST/User's Guide.pdf"
    fi
    # Preserve SPT's Classic resource fork as a portable sidecar file before stripping xattrs
    if [ -f "${SPT_BIN}/..namedfork/rsrc" ]; then
        cp "${SPT_BIN}/..namedfork/rsrc" "$ASSET_DST/HD/SpongeBob SquarePants Typing/mac/SPT.rsrc"
    fi
    # Strip Classic FinderInfo/resource-fork xattrs from copied bundle so codesign stays clean
    xattr -cr "$BUNDLE_DIR"
fi

echo "==> Ad-hoc code signing bundle..."
codesign --force --deep --sign - "$BUNDLE_DIR"

echo "==> Verifying Universal binary & signature:"
lipo -info "$MACOS_DIR/spongebob-typing"
codesign --verify --deep --strict "$BUNDLE_DIR"
du -sh "$BUNDLE_DIR"

if [ "$BUILD_DMG" -eq 1 ]; then
    echo "==> Packaging distributable DMG at $DMG_PATH..."
    DMG_STAGE="$(mktemp -d "${TMPDIR:-/tmp}/spt-dmg.XXXXXX")"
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
    ls -lh "$DMG_PATH"
fi

echo "==> Done! Launch standalone app or open installer DMG:"
echo "    open \"$BUNDLE_DIR\""
if [ "$BUILD_DMG" -eq 1 ]; then
    echo "    open \"$DMG_PATH\""
fi
