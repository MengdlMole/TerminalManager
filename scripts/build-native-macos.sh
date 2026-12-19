#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
test "$(uname -s)" = Darwin || { echo 'Requires macOS' >&2; exit 1; }
cargo build --manifest-path native/Cargo.toml --release --locked --bins
app="native/target/release/Terminal Manager Native.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp native/target/release/terminal-manager-native "$app/Contents/MacOS/"
cp src-tauri/icons/icon.icns "$app/Contents/Resources/"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' native/Cargo.toml | head -1)
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Terminal Manager Native</string>
<key>CFBundleIdentifier</key><string>dev.local.terminalmanager.native</string>
<key>CFBundleExecutable</key><string>terminal-manager-native</string>
<key>CFBundleIconFile</key><string>icon.icns</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "$PWD/$app"
