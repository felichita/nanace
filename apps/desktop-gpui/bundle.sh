#!/bin/sh
# Builds "Nanace.app" for macOS, which shows an icon only for a bundle.
# build-helpers.sh builds the helper programs first; NANACE_HELPERS takes them
# from elsewhere.
#
#   ./bundle.sh [target triple]
set -eu
cd "$(dirname "$0")"

host="$(rustc -vV | sed -n 's/^host: //p')"
triple="${1:-$host}"
out="${CARGO_TARGET_DIR:-target}"
if [ "$triple" = "$host" ]; then
    cargo build --release --locked
    binary="$out/release/nanace-desktop"
else
    cargo build --release --locked --target "$triple"
    binary="$out/$triple/release/nanace-desktop"
fi
app="target/bundle/Nanace.app"
helpers="${NANACE_HELPERS:-binaries}"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/"
for name in nanace-mcp nanace-p2p; do
    cp "$helpers/$name-$triple" "$app/Contents/MacOS/$name"
    codesign --force --sign - "$app/Contents/MacOS/$name"
done
cp icons/icon.icns "$app/Contents/Resources/"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDisplayName</key><string>Nanace</string>
  <key>CFBundleExecutable</key><string>nanace-desktop</string>
  <key>CFBundleIconFile</key><string>icon.icns</string>
  <key>CFBundleIdentifier</key><string>dev.nanace.desktop-gpui</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Nanace</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign --force --sign - "$app"
echo "$PWD/$app"
