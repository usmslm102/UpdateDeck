#!/usr/bin/env bash
# Run from the repository root after cargo build --release --locked.
set -euo pipefail
name="UpdateDeck-${1:?expected a platform name}"
mkdir -p dist
stage=$(mktemp -d)
cp LICENSE README.md SECURITY.md "$stage/"
case "$1" in
  windows-x86_64)
    cp target/release/updatedeck.exe "$stage/UpdateDeck.exe"
    archive="$name.zip"
    7z a -tzip "dist/$archive" "$stage/"*
    ;;
  macos-arm64)
    app="$stage/UpdateDeck.app"
    mkdir -p "$app/Contents/MacOS"
    cp target/release/updatedeck "$app/Contents/MacOS/updatedeck"
    version=$(awk -F'"' '/^version = / {print $2;exit}' Cargo.toml)
    cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleName</key><string>UpdateDeck</string>
<key>CFBundleIdentifier</key><string>io.github.usmslm102.updatedeck</string>
<key>CFBundleExecutable</key><string>updatedeck</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
    plutil -lint "$app/Contents/Info.plist"
    codesign --force --sign - "$app"
    codesign --verify --strict "$app"
    archive="$name.zip"
    ditto -c -k --norsrc "$stage" "dist/$archive"
    ;;
  ubuntu-24.04-x86_64)
    cp target/release/updatedeck "$stage/"
    archive="$name.tar.gz"
    tar -czf "dist/$archive" -C "$stage" .
    ;;
  *) exit 2 ;;
esac
cd dist
if command -v sha256sum >/dev/null; then
  sha256sum "$archive" > "$archive.sha256"
else
  shasum -a 256 "$archive" > "$archive.sha256"
fi
