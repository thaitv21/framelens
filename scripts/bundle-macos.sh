#!/usr/bin/env bash
# Builds dist/Framelens.app (universal: Apple silicon + Intel) and a zip of it for a GitHub release.
#
#   scripts/bundle-macos.sh
#
# Needs Xcode Command Line Tools and both Rust targets:
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin
# The app is ad-hoc signed, not notarized: see "Install" in the README for opening it the first time.
set -euo pipefail

cd "$(dirname "$0")/.."
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
DIST=dist
APP="$DIST/Framelens.app"
ZIP="$DIST/Framelens-$VERSION-macos-universal.zip"
export MACOSX_DEPLOYMENT_TARGET=11.0

for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --locked --target "$target"
done

rm -rf "${APP:?}" "${ZIP:?}"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/framelens" \
  target/aarch64-apple-darwin/release/framelens \
  target/x86_64-apple-darwin/release/framelens

# App icon: every size Finder and the Dock ask for, rendered from assets/icon.svg.
ICONSET=$(mktemp -d)/AppIcon.iconset
mkdir -p "$ICONSET"
cargo build --release --locked --example render_icon
for size in 16 32 128 256 512; do
  target/release/examples/render_icon "$ICONSET/icon_${size}x${size}.png" "$size"
  target/release/examples/render_icon "$ICONSET/icon_${size}x${size}@2x.png" $((size * 2))
done
iconutil -c icns -o "$APP/Contents/Resources/AppIcon.icns" "$ICONSET"
rm -rf "${ICONSET:?}"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Framelens</string>
  <key>CFBundleDisplayName</key><string>Framelens</string>
  <key>CFBundleIdentifier</key><string>dev.framelens.framelens</string>
  <key>CFBundleExecutable</key><string>framelens</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>Licensed under the Apache License, Version 2.0</string>
</dict>
</plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null

codesign --force --sign - --timestamp=none "$APP"
codesign --verify --strict "$APP"

ditto -c -k --keepParent "$APP" "$ZIP"
# The checksum names the zip alone, so `shasum -c` works next to a downloaded copy.
(cd "$DIST" && shasum -a 256 "$(basename "$ZIP")") | tee "$ZIP.sha256"
echo "Built $APP and $ZIP"
