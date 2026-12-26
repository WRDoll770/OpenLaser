#!/bin/bash
# Builds target/mac/OpenLaser.app, on a Mac with Rust and the Xcode command line
# tools:
#
#   scripts/build-mac-app.sh               for this Mac
#   scripts/build-mac-app.sh --universal   for Apple Silicon and Intel
set -euo pipefail
cd "$(dirname "$0")/.."

case "$(uname -m)" in
    arm64) targets=(aarch64-apple-darwin) ;;
    *) targets=(x86_64-apple-darwin) ;;
esac
if [[ "${1:-}" == --universal ]]; then
    targets=(aarch64-apple-darwin x86_64-apple-darwin)
fi

# The same for every part of the program, including C code.
export MACOSX_DEPLOYMENT_TARGET=11.0

binaries=()
for target in "${targets[@]}"; do
    if command -v rustup >/dev/null; then
        rustup target add "$target"
    fi
    cargo build --release --locked -p app-ui --target "$target"
    binaries+=("target/$target/release/openlaser")
done

# Put together next to the old app, so that a failure leaves that one alone.
out=target/mac
app="$out/new/OpenLaser.app"
rm -rf "$out/new"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create -output "$app/Contents/MacOS/openlaser" "${binaries[@]}"

icons="$out/new/icon.iconset"
mkdir "$icons"
for size in 16 32 128 256 512; do
    sips -z $size $size assets/icon.png --out "$icons/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double assets/icon.png --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns -o "$app/Contents/Resources/icon.icns" "$icons"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
build=$(git rev-list --count HEAD 2>/dev/null || echo 0)
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>OpenLaser</string>
    <key>CFBundleDisplayName</key><string>OpenLaser</string>
    <key>CFBundleIdentifier</key><string>app.openlaser.OpenLaser</string>
    <key>CFBundleExecutable</key><string>openlaser</string>
    <key>CFBundleIconFile</key><string>icon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$build</string>
    <key>CFBundleDevelopmentRegion</key><string>de</string>
    <key>CFBundleLocalizations</key><array><string>de</string></array>
    <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.music</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSDesktopFolderUsageDescription</key><string>OpenLaser sucht hier nach Songs, die du importieren möchtest.</string>
    <key>NSDocumentsFolderUsageDescription</key><string>OpenLaser sucht hier nach Songs, die du importieren möchtest.</string>
    <key>NSDownloadsFolderUsageDescription</key><string>OpenLaser sucht hier nach Songs, die du importieren möchtest.</string>
    <key>NSRemovableVolumesUsageDescription</key><string>OpenLaser richtet hier Wiederherstellungssticks ein und erkennt sie, wenn du das Passwort vergessen hast. Songs lassen sich ebenso von hier importieren.</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"

# Signed without a certificate, which Apple Silicon needs at the very least.
codesign --force --sign - "$app"
codesign --verify --strict "$app"

rm -rf "$out/OpenLaser.app"
mv "$app" "$out/OpenLaser.app"
rm -rf "$out/new"
echo "$PWD/$out/OpenLaser.app"
