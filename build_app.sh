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

TARGET="$DEFAULT_TARGET"
BUILD_DMG=1

for arg in "$@"; do
    case "$arg" in
        --app-only)
            BUILD_DMG=0
            ;;
        *)
            TARGET="$arg"
            ;;
    esac
done

DIST_DIR="dist"
APP_BUNDLE="$DIST_DIR/$APP_NAME.app"
DMG_PATH="$DIST_DIR/$APP_NAME.dmg"
RESOURCES_DIR="$APP_BUNDLE/Contents/Resources"
PLIST_PATH="$APP_BUNDLE/Contents/Info.plist"

ICON_COMPOSER_SRC="gfx/aptie.icon"
ICON_PNG_SRC="gfx/aptie-iOS-Default-1024x1024@1x.png"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

embed_icon() {
    HAS_ASSETS_CAR=0

    # 1. Compile Liquid Glass .icon bundle if Xcode's actool is available
    if [ -d "$ICON_COMPOSER_SRC" ] && xcrun --find actool >/dev/null 2>&1; then
        echo "Compiling $ICON_COMPOSER_SRC with actool..."
        if xcrun actool "$ICON_COMPOSER_SRC" \
            --compile "$RESOURCES_DIR" \
            --output-format human-readable-text \
            --warnings --errors \
            --output-partial-info-plist "$TMP_DIR/icon-Info.plist" \
            --app-icon "aptie" \
            --include-all-app-icons \
            --enable-on-demand-resources NO \
            --development-region en \
            --target-device mac \
            --minimum-deployment-target 13.0 \
            --platform macosx >/dev/null 2>&1; then
            [ -f "$RESOURCES_DIR/Assets.car" ] && HAS_ASSETS_CAR=1
        fi
    fi

    # 2. Ensure a classic .icns file is always present alongside Assets.car
    if [ ! -f "$RESOURCES_DIR/aptie.icns" ]; then
        if [ ! -f "$ICON_PNG_SRC" ]; then
            echo "Error: Missing icon source at $ICON_PNG_SRC" >&2
            exit 1
        fi

        echo "Generating aptie.icns from $ICON_PNG_SRC..."
        ICONSET_DIR="$TMP_DIR/aptie.iconset"
        mkdir -p "$ICONSET_DIR"

        sips -z 16 16     "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_16x16.png"      >/dev/null
        sips -z 32 32     "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_16x16@2x.png"   >/dev/null
        sips -z 32 32     "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_32x32.png"      >/dev/null
        sips -z 64 64     "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_32x32@2x.png"   >/dev/null
        sips -z 128 128   "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_128x128.png"    >/dev/null
        sips -z 256 256   "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_128x128@2x.png" >/dev/null
        sips -z 256 256   "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_256x256.png"    >/dev/null
        sips -z 512 512   "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_256x256@2x.png" >/dev/null
        sips -z 512 512   "$ICON_PNG_SRC" --out "$ICONSET_DIR/icon_512x512.png"    >/dev/null
        cp "$ICON_PNG_SRC"                      "$ICONSET_DIR/icon_512x512@2x.png"

        iconutil -c icns "$ICONSET_DIR" -o "$RESOURCES_DIR/aptie.icns"
    fi

    # 3. Point Info.plist to the embedded icon assets
    /usr/libexec/PlistBuddy -c "Delete :CFBundleIconFile" "$PLIST_PATH" 2>/dev/null || true
    /usr/libexec/PlistBuddy -c "Add :CFBundleIconFile string aptie" "$PLIST_PATH"

    if [ "$HAS_ASSETS_CAR" -eq 1 ]; then
        /usr/libexec/PlistBuddy -c "Delete :CFBundleIconName" "$PLIST_PATH" 2>/dev/null || true
        /usr/libexec/PlistBuddy -c "Add :CFBundleIconName string aptie" "$PLIST_PATH"
    fi
}

build_app() {
    echo "==> [1/2] Building $APP_NAME.app ($TARGET)..."
    cargo build --release --target "$TARGET"

    rm -rf "$APP_BUNDLE"
    mkdir -p "$APP_BUNDLE/Contents/MacOS"
    mkdir -p "$RESOURCES_DIR"

    cp "target/$TARGET/release/$APP_NAME" "$APP_BUNDLE/Contents/MacOS/$APP_NAME"
    cp "Info.plist" "$PLIST_PATH"
    chmod +x "$APP_BUNDLE/Contents/MacOS/$APP_NAME"

    embed_icon

    # Ad-hoc sign the completed .app bundle and refresh Finder metadata
    codesign --force --deep --sign - "$APP_BUNDLE"
    touch "$APP_BUNDLE"

    echo "Built app bundle with icon at: $APP_BUNDLE"
}

build_dmg() {
    echo "==> [2/2] Packaging $DMG_PATH..."
    rm -f "$DMG_PATH"

    DMG_STAGING="$TMP_DIR/dmg"
    mkdir -p "$DMG_STAGING"

    ditto "$APP_BUNDLE" "$DMG_STAGING/$APP_NAME.app"
    ln -s /Applications "$DMG_STAGING/Applications"

    if ! diskutil image create from \
        --volumeName "$APP_NAME" \
        --format UDZO \
        "$DMG_STAGING" \
        "$DMG_PATH" >/dev/null 2>&1; then
        rm -f "$DMG_PATH"
        hdiutil create \
            -volname "$APP_NAME" \
            -srcfolder "$DMG_STAGING" \
            -ov \
            -format UDZO \
            "$DMG_PATH" >/dev/null
    fi

    codesign --force --sign - "$DMG_PATH"

    echo "Built disk image at: $DMG_PATH"
}

build_app

if [ "$BUILD_DMG" -eq 1 ]; then
    build_dmg
fi
