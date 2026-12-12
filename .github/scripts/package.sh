#!/usr/bin/env bash
# Packages a release build into the files people download.
#
#   bash .github/scripts/package.sh <platform> [version]
#
# Run from the repository root after `cargo build --release --locked -p updatedeck-gui`.
# The version defaults to the workspace version in Cargo.toml.
#
#   macos-arm64           UpdateDeck-<v>-macos-<arch>.dmg and .zip (app bundle).
#                         Universal (Apple silicon + Intel) when both
#                         target/{aarch64,x86_64}-apple-darwin/release builds exist.
#   windows-x86_64        UpdateDeck-<v>-windows-x64-setup.exe (Inno Setup installer)
#                         and UpdateDeck-<v>-windows-x64-portable.zip
#   ubuntu-24.04-x86_64   UpdateDeck-<v>-linux-x86_64.tar.gz and updatedeck_<v>_amd64.deb
#
# Every file gets a line in dist/SHA256SUMS-<platform>.txt.
set -euo pipefail
platform="${1:?expected a platform name}"
version="${2:-$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)}"
version="${version#v}"
# Numeric part, for places that don't accept pre-release labels.
numeric="${version%%-*}"
mkdir -p dist
stage=$(mktemp -d)
made=()

case "$platform" in
  macos-*)
    arm=target/aarch64-apple-darwin/release/updatedeck
    intel=target/x86_64-apple-darwin/release/updatedeck
    if [[ -f "$arm" && -f "$intel" ]]; then
      arch=universal
    else
      arch=arm64
    fi
    app="$stage/UpdateDeck.app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    if [[ "$arch" == universal ]]; then
      lipo -create -output "$app/Contents/MacOS/updatedeck" "$arm" "$intel"
    else
      cp target/release/updatedeck "$app/Contents/MacOS/updatedeck"
    fi
    lipo -info "$app/Contents/MacOS/updatedeck"
    cp assets/UpdateDeck.icns "$app/Contents/Resources/UpdateDeck.icns"
    cp LICENSE "$app/Contents/Resources/"
    cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>UpdateDeck</string>
<key>CFBundleDisplayName</key><string>UpdateDeck</string>
<key>CFBundleIdentifier</key><string>io.github.usmslm102.updatedeck</string>
<key>CFBundleExecutable</key><string>updatedeck</string>
<key>CFBundleIconFile</key><string>UpdateDeck</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundleVersion</key><string>$numeric</string>
<key>CFBundleShortVersionString</key><string>$numeric</string>
<key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
<key>LSMinimumSystemVersion</key><string>11.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSHumanReadableCopyright</key><string>Apache License 2.0</string>
</dict></plist>
PLIST
    plutil -lint "$app/Contents/Info.plist"
    # Ad hoc signature: the app isn't notarized (see README).
    codesign --force --sign - "$app"
    codesign --verify --strict "$app"

    zip="UpdateDeck-$version-macos-$arch.zip"
    ditto -c -k --norsrc --keepParent "$app" "dist/$zip"
    made+=("$zip")

    # Disk image: the app and a link to /Applications to drag it onto.
    dmg_root="$stage/dmg"
    mkdir -p "$dmg_root"
    cp -R "$app" "$dmg_root/"
    ln -s /Applications "$dmg_root/Applications"
    dmg="UpdateDeck-$version-macos-$arch.dmg"
    hdiutil create -volname "UpdateDeck $version" -srcfolder "$dmg_root" \
      -fs HFS+ -format UDZO -imagekey zlib-level=9 -ov "dist/$dmg"
    hdiutil verify "dist/$dmg"
    made+=("$dmg")
    ;;

  windows-*)
    exe=target/release/updatedeck.exe
    portable="$stage/UpdateDeck"
    mkdir -p "$portable"
    cp "$exe" "$portable/UpdateDeck.exe"
    cp LICENSE README.md SECURITY.md "$portable/"
    zip="UpdateDeck-$version-windows-x64-portable.zip"
    (cd "$stage" && 7z a -tzip "$OLDPWD/dist/$zip" UpdateDeck >/dev/null)
    made+=("$zip")

    iscc=""
    for c in "$(command -v iscc || true)" "/c/Program Files (x86)/Inno Setup 6/ISCC.exe" "/c/Program Files/Inno Setup 6/ISCC.exe"; do
      if [[ -n "$c" && -f "$c" ]]; then iscc="$c"; break; fi
    done
    [[ -n "$iscc" ]] || { echo "Inno Setup (ISCC.exe) not found" >&2; exit 1; }
    setup="UpdateDeck-$version-windows-x64-setup"
    "$iscc" //Q "//DAppVersion=$numeric" "//DOutputName=$setup" packaging/windows/UpdateDeck.iss
    made+=("$setup.exe")
    ;;

  ubuntu-*|linux-*)
    bin=target/release/updatedeck
    # Portable archive.
    tdir="$stage/UpdateDeck-$version-linux-x86_64"
    mkdir -p "$tdir"
    cp "$bin" "$tdir/updatedeck"
    cp LICENSE README.md SECURITY.md packaging/linux/updatedeck.desktop "$tdir/"
    cp assets/icon-256.png "$tdir/updatedeck.png"
    tgz="UpdateDeck-$version-linux-x86_64.tar.gz"
    tar -czf "dist/$tgz" -C "$stage" "UpdateDeck-$version-linux-x86_64"
    made+=("$tgz")

    # Debian package. Debian orders `~` before release, so 0.1.0~alpha.1 < 0.1.0.
    debver="${version//-/\~}"
    root="$stage/deb"
    install -Dm755 "$bin" "$root/usr/bin/updatedeck"
    install -Dm644 packaging/linux/updatedeck.desktop "$root/usr/share/applications/updatedeck.desktop"
    install -Dm644 assets/icon-256.png "$root/usr/share/icons/hicolor/256x256/apps/updatedeck.png"
    install -Dm644 LICENSE "$root/usr/share/doc/updatedeck/copyright"
    install -Dm644 README.md "$root/usr/share/doc/updatedeck/README.md"
    # Shared libraries the binary links against, as package dependencies.
    mkdir -p "$stage/shlibs/debian"
    echo "Source: updatedeck" > "$stage/shlibs/debian/control"
    cp "$bin" "$stage/shlibs/updatedeck"
    depends=$(cd "$stage/shlibs" && dpkg-shlibdeps -O updatedeck 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
    # Libraries loaded at run time (dlopen), so shlibdeps cannot see them.
    for lib in libvulkan1 libxkbcommon-x11-0 libwayland-client0; do
        case ", $depends," in
            *", $lib "* | *", $lib,"*) ;;
            *) depends="${depends:+$depends, }$lib" ;;
        esac
    done
    size=$(du -sk "$root" | cut -f1)
    mkdir -p "$root/DEBIAN"
    cat > "$root/DEBIAN/control" <<CONTROL
Package: updatedeck
Version: $debver
Section: utils
Priority: optional
Architecture: amd64
Maintainer: UpdateDeck contributors <https://github.com/usmslm102/UpdateDeck/issues>
Installed-Size: $size
Depends: $depends
Recommends: mesa-vulkan-drivers
Homepage: https://github.com/usmslm102/UpdateDeck
Description: Read-only control panel for software updates
 UpdateDeck shows which apps, system packages and developer tools have
 updates, why, and how to install them. It never installs anything itself.
CONTROL
    # The file name keeps the tag's "-": GitHub renames "~" in uploaded assets.
    deb="updatedeck_${version}_amd64.deb"
    dpkg-deb --root-owner-group --build "$root" "dist/$deb"
    dpkg-deb --info "dist/$deb" | sed -n '/Package:/,/Description:/p'
    made+=("$deb")
    ;;

  *) echo "unknown platform: $platform" >&2; exit 2 ;;
esac

cd dist
sum() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
sum "${made[@]}" > "SHA256SUMS-$platform.txt"
cat "SHA256SUMS-$platform.txt"
