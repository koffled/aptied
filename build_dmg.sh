#!/bin/sh
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
cd "$SCRIPT_DIR"

APP_NAME="aptied"
VOL_NAME="aptied (Unsigned)"
DIST_DIR="dist"
APP_BUNDLE="$DIST_DIR/$APP_NAME.app"
DMG_PATH="$DIST_DIR/"$APP_NAME"_unsigned.dmg"

if [ ! -d "$APP_BUNDLE" ]; then
    ./build_app.sh "$@"
fi

TMP_DIR="$(mktemp -d)"
MOUNT_DIR=""
cleanup() {
    if [ -n "$MOUNT_DIR" ] && [ -d "$MOUNT_DIR" ]; then
        hdiutil detach "$MOUNT_DIR" -force >/dev/null 2>&1 || true
    fi
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

generate_dmg_background() {
    BG_OUT="$1"
    command -v swift >/dev/null 2>&1 || return 1

    swift - "$BG_OUT" <<'SWIFT'
import AppKit

let outPath = CommandLine.arguments[1]
let width: CGFloat = 540
let height: CGFloat = 332
let scale: CGFloat = 2.0

guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil,
    pixelsWide: Int(width * scale),
    pixelsHigh: Int(height * scale),
    bitsPerSample: 8,
    samplesPerPixel: 4,
    hasAlpha: true,
    isPlanar: false,
    colorSpaceName: .deviceRGB,
    bytesPerRow: 0,
    bitsPerPixel: 0
) else { exit(1) }

rep.size = NSSize(width: width, height: height)

NSGraphicsContext.saveGraphicsState()
guard let ctx = NSGraphicsContext(bitmapImageRep: rep) else { exit(1) }
NSGraphicsContext.current = ctx

let bgRect = NSRect(x: 0, y: 0, width: width, height: height)
let gradient = NSGradient(
    starting: NSColor(calibratedRed: 0.11, green: 0.12, blue: 0.14, alpha: 1.0),
    ending: NSColor(calibratedRed: 0.16, green: 0.17, blue: 0.20, alpha: 1.0)
)
gradient?.draw(in: bgRect, angle: 90)

// Left-pointing arrow from aptied.app (right, x=395) to Applications (left, x=145)
let arrowY: CGFloat = 204
let arrowPath = NSBezierPath()
arrowPath.lineWidth = 3.0
arrowPath.lineCapStyle = .round
arrowPath.lineJoinStyle = .round
arrowPath.move(to: NSPoint(x: 318, y: arrowY))
arrowPath.line(to: NSPoint(x: 222, y: arrowY))
arrowPath.move(to: NSPoint(x: 236, y: arrowY + 11))
arrowPath.line(to: NSPoint(x: 222, y: arrowY))
arrowPath.line(to: NSPoint(x: 236, y: arrowY - 11))
NSColor(calibratedWhite: 0.85, alpha: 0.85).setStroke()
arrowPath.stroke()

let centerStyle = NSMutableParagraphStyle()
centerStyle.alignment = .center

let hintAttrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 12, weight: .medium),
    .foregroundColor: NSColor(calibratedWhite: 0.88, alpha: 0.9),
    .paragraphStyle: centerStyle
]
NSString(string: "Drag aptied to Applications to install")
    .draw(in: NSRect(x: 40, y: 106, width: width - 80, height: 20), withAttributes: hintAttrs)

// Unsigned Gatekeeper notice banner
let cardRect = NSRect(x: 36, y: 20, width: width - 72, height: 74)
let cardPath = NSBezierPath(roundedRect: cardRect, xRadius: 10, yRadius: 10)
NSColor(calibratedRed: 0.98, green: 0.72, blue: 0.22, alpha: 0.12).setFill()
cardPath.fill()
NSColor(calibratedRed: 0.98, green: 0.72, blue: 0.22, alpha: 0.45).setStroke()
cardPath.lineWidth = 1.0
cardPath.stroke()

let titleAttrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 11, weight: .bold),
    .foregroundColor: NSColor(calibratedRed: 1.0, green: 0.80, blue: 0.35, alpha: 1.0),
    .paragraphStyle: centerStyle
]
NSString(string: "UNSIGNED BUILD — GATEKEEPER NOTICE")
    .draw(in: NSRect(x: 46, y: 68, width: width - 92, height: 18), withAttributes: titleAttrs)

let subAttrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 10.5, weight: .regular),
    .foregroundColor: NSColor(calibratedWhite: 0.82, alpha: 0.9),
    .paragraphStyle: centerStyle
]
NSString(string: "After moving to Applications, run in Terminal before opening:")
    .draw(in: NSRect(x: 46, y: 48, width: width - 92, height: 18), withAttributes: subAttrs)

let cmdAttrs: [NSAttributedString.Key: Any] = [
    .font: NSFont.monospacedSystemFont(ofSize: 11, weight: .semibold),
    .foregroundColor: NSColor.white,
    .paragraphStyle: centerStyle
]
NSString(string: "xattr -cr /Applications/aptied.app")
    .draw(in: NSRect(x: 46, y: 26, width: width - 92, height: 18), withAttributes: cmdAttrs)

NSGraphicsContext.restoreGraphicsState()

guard let pngData = rep.representation(using: .png, properties: [:]) else { exit(1) }
try pngData.write(to: URL(fileURLWithPath: outPath))
SWIFT
}

echo "Packaging $DMG_PATH..."
rm -f "$DMG_PATH"

DMG_STAGING="$TMP_DIR/dmg"
RW_DMG="$TMP_DIR/$APP_NAME-rw.dmg"
mkdir -p "$DMG_STAGING/.background"

ditto "$APP_BUNDLE" "$DMG_STAGING/$APP_NAME.app"
ln -s /Applications "$DMG_STAGING/Applications"

if [ -f "$APP_BUNDLE/Contents/Resources/aptie.icns" ]; then
    cp "$APP_BUNDLE/Contents/Resources/aptie.icns" "$DMG_STAGING/.VolumeIcon.icns"
fi

HAS_BG=0
if generate_dmg_background "$DMG_STAGING/.background/background.png"; then
    HAS_BG=1
fi

if [ -d "/Volumes/$VOL_NAME" ]; then
    hdiutil detach "/Volumes/$VOL_NAME" -force >/dev/null 2>&1 || true
fi

hdiutil create \
    -srcfolder "$DMG_STAGING" \
    -volname "$VOL_NAME" \
    -fs HFS+ \
    -fsargs "-c c=64,a=16,e=16" \
    -format UDRW \
    -size 64m \
    "$RW_DMG" >/dev/null

MOUNT_DIR="$(hdiutil attach -readwrite -noverify -noautoopen "$RW_DMG" | awk -F'\t' '/\/Volumes\// {print $NF; exit}')"
MOUNT_BASENAME="$(basename "$MOUNT_DIR")"

if command -v SetFile >/dev/null 2>&1 && [ -f "$MOUNT_DIR/.VolumeIcon.icns" ]; then
    SetFile -a C "$MOUNT_DIR" 2>/dev/null || true
fi

if ! osascript <<EOF >/dev/null 2>&1
tell application "Finder"
    tell disk "$MOUNT_BASENAME"
        open
        set current view of container window to icon view
        set toolbar visible of container window to false
        set statusbar visible of container window to false
        set the bounds of container window to {200, 140, 740, 500}
        set viewOptions to the icon view options of container window
        set arrangement of viewOptions to not arranged
        set icon size of viewOptions to 96
        set text size of viewOptions to 13
        if $HAS_BG is 1 then
            set background picture of viewOptions to file ".background:background.png"
        end if
        set position of item "Applications" of container window to {145, 130}
        set position of item "$APP_NAME.app" of container window to {395, 130}
        update without registering applications
        delay 1
        close
    end tell
end tell
EOF
then
    echo "Warning: Could not configure Finder window layout automatically." >&2
fi

sync
bless --folder "$MOUNT_DIR" --openfolder "$MOUNT_DIR" >/dev/null 2>&1 || true
hdiutil detach "$MOUNT_DIR" -quiet
MOUNT_DIR=""

hdiutil convert "$RW_DMG" -format UDZO -imagekey zlib-level=9 -o "$DMG_PATH" >/dev/null
codesign --force --sign - "$DMG_PATH"

echo "Built disk image at: $DMG_PATH"
