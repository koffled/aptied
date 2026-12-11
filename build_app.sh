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
DIST_DIR="dist"
APP_BUNDLE="$DIST_DIR/$APP_NAME.app"

echo "Building $APP_NAME for $TARGET..."
cargo build --release --target "$TARGET"

rm -rf "$APP_BUNDLE"
mkdir -p "$APP_BUNDLE/Contents/MacOS"
mkdir -p "$APP_BUNDLE/Contents/Resources"

cp "target/$TARGET/release/$APP_NAME" "$APP_BUNDLE/Contents/MacOS/$APP_NAME"
cp "Info.plist" "$APP_BUNDLE/Contents/Info.plist"
chmod +x "$APP_BUNDLE/Contents/MacOS/$APP_NAME"

codesign --force --deep --sign - "$APP_BUNDLE"

echo "Built self-contained bundle at: $APP_BUNDLE"