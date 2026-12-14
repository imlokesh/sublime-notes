#!/bin/sh
# Builds "Sublime Notes.app" (one universal binary: Apple Silicon and Intel) and a .dmg with it,
# into target/macos/. Run on a Mac from anywhere: sh macos/bundle.sh. Needs Rust (rustup) and
# the Xcode command line tools (lipo, sips, iconutil, codesign, hdiutil).
#
# The app is signed ad hoc, not with a Developer ID, and isn't notarized: macOS asks for
# confirmation the first time it's opened (see the README).
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
OUT=target/macos
APP="$OUT/Sublime Notes.app"
# wry's WKWebView features need 10.15; this also stamps the binaries with it
export MACOSX_DEPLOYMENT_TARGET=10.15

rustup target add aarch64-apple-darwin x86_64-apple-darwin
for t in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release --locked --target "$t"
done

rm -rf "$OUT"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/sublime-notes" \
    target/aarch64-apple-darwin/release/sublime-notes \
    target/x86_64-apple-darwin/release/sublime-notes

# the app icon, from the 1024 px drawing (assets/make_icon.py)
ICONSET="$OUT/AppIcon.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
    sips -z "$s" "$s" assets/icon-1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
    d=$((s * 2))
    sips -z "$d" "$d" assets/icon-1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Sublime Notes</string>
    <key>CFBundleDisplayName</key>
    <string>Sublime Notes</string>
    <key>CFBundleIdentifier</key>
    <string>com.imlokesh.sublime-notes</string>
    <key>CFBundleExecutable</key>
    <string>sublime-notes</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$VERSION</string>
    <key>CFBundleVersion</key>
    <string>$VERSION</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>LSMinimumSystemVersion</key>
    <string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.productivity</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
</dict>
</plist>
PLIST
cp README.md LICENSE "$APP/Contents/Resources/"

# Apple Silicon refuses unsigned code; an ad hoc signature over the whole bundle is enough to run
codesign --force --deep --sign - "$APP"

STAGE="$OUT/dmg"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "Sublime Notes" -srcfolder "$STAGE" -ov -format UDZO "$OUT/SublimeNotes-$VERSION-macos.dmg"
rm -rf "$STAGE"
echo "built $OUT/SublimeNotes-$VERSION-macos.dmg"
