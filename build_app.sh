#!/bin/sh
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
cd "$SCRIPT_DIR"

APP_NAME="aptied"
if [ "$(uname -m)" = "arm64" ]; then
    DEFAULT_TARGET="aarch64-apple-darwin"
else
    DEFAULT_TARGET="x86_64-apple-darwin"
fi
TARGET="${1:-$DEFAULT_TARGET}"
APP_BUNDLE="dist/$APP_NAME.app"
RESOURCES_DIR="$APP_BUNDLE/Contents/Resources"
PLIST_PATH="$APP_BUNDLE/Contents/Info.plist"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

echo "Building $APP_NAME for $TARGET..."
cargo build --release --target "$TARGET"

rm -rf "$APP_BUNDLE"
mkdir -p "$APP_BUNDLE/Contents/MacOS" "$RESOURCES_DIR"

cp "target/$TARGET/release/$APP_NAME" "$APP_BUNDLE/Contents/MacOS/$APP_NAME"
cp "Info.plist" "$PLIST_PATH"
APP_VERSION="$(sed -n 's/^[[:space:]]*version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $APP_VERSION" "$PLIST_PATH"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $APP_VERSION" "$PLIST_PATH"
chmod +x "$APP_BUNDLE/Contents/MacOS/$APP_NAME"

if [ -d "gfx/aptie.icon" ] && xcrun --find actool >/dev/null 2>&1; then
    xcrun actool "gfx/aptie.icon" --compile "$RESOURCES_DIR" \
        --output-format human-readable-text --warnings --errors \
        --output-partial-info-plist "$TMP_DIR/icon.plist" \
        --app-icon "aptie" --include-all-app-icons \
        --enable-on-demand-resources NO --development-region en \
        --target-device mac --minimum-deployment-target 13.0 \
        --platform macosx >/dev/null 2>&1 || true
    /usr/libexec/PlistBuddy -c "Delete :CFBundleIconName" "$PLIST_PATH" 2>/dev/null || true
    /usr/libexec/PlistBuddy -c "Add :CFBundleIconName string aptie" "$PLIST_PATH"
fi

if [ ! -f "$RESOURCES_DIR/aptie.icns" ] && [ -f "gfx/aptie-iOS-Default-1024x1024@1x.png" ]; then
    ICONSET="$TMP_DIR/aptie.iconset"
    mkdir -p "$ICONSET"
    for sz in 16 32 128 256 512; do
        dbl=$((sz * 2))
        sips -z "$sz" "$sz" "gfx/aptie-iOS-Default-1024x1024@1x.png" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
        sips -z "$dbl" "$dbl" "gfx/aptie-iOS-Default-1024x1024@1x.png" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
    done
    iconutil -c icns "$ICONSET" -o "$RESOURCES_DIR/aptie.icns"
fi

/usr/libexec/PlistBuddy -c "Delete :CFBundleIconFile" "$PLIST_PATH" 2>/dev/null || true
/usr/libexec/PlistBuddy -c "Add :CFBundleIconFile string aptie" "$PLIST_PATH"

codesign --force --deep --sign - "$APP_BUNDLE"
touch "$APP_BUNDLE"

echo "Built self-contained bundle at: $APP_BUNDLE"
