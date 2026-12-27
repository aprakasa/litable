#!/usr/bin/env bash
# Packs a finished release build into dist/.
# Usage: scripts/package.sh <rust target> <package name, such as linux-x64>
set -euo pipefail
cd "$(dirname "$0")/.."

target=$1
name=$2
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
package="litable-$version-$name"
build="target/$target/release"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p dist

# Some systems only have one of these names.
python=$(command -v python || command -v python3)
"$python" scripts/licenses.py "$target" "$work/licenses"

windows() {
    mkdir "$work/$package"
    cp "$build/litable.exe" README.md LICENSE "$work/$package/"
    cp -R "$work/licenses" "$work/$package/"
    (cd "$work" && 7z a -bso0 "$package.zip" "$package")
    mv "$work/$package.zip" dist/
}

macos() {
    local contents="$work/Litable.app/Contents"
    mkdir -p "$contents/MacOS" "$contents/Resources"
    cp "$build/litable" "$contents/MacOS/"
    cp assets/litable.icns LICENSE "$contents/Resources/"
    cp -R "$work/licenses" "$contents/Resources/"
    sed "s/@VERSION@/$version/" packaging/Info.plist > "$contents/Info.plist"
    # Not notarized: only a signature that lets the app start on Apple silicon.
    codesign --force --sign - "$work/Litable.app"
    ditto -c -k --keepParent "$work/Litable.app" "dist/$package.zip"
}

linux() {
    local root="$work/$package"
    install -D -m 755 "$build/litable" "$root/usr/bin/litable"
    install -D -m 644 packaging/litable.desktop "$root/usr/share/applications/litable.desktop"
    install -D -m 644 assets/litable.png "$root/usr/share/icons/hicolor/512x512/apps/litable.png"
    install -D -m 644 LICENSE "$root/usr/share/doc/litable/copyright"
    install -D -m 644 -t "$root/usr/share/doc/litable/licenses" "$work/licenses/"*
    tar -C "$work" -czf "dist/$package.tar.gz" "$package"

    # dpkg-shlibdeps finds the libraries the binary links to. CPUI loads those for
    # windows and keyboards when it starts, and asks fontconfig for the fonts.
    local loaded="libx11-6, libx11-xcb1, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, fontconfig"
    mkdir -p "$work/shlibs/debian"
    touch "$work/shlibs/debian/control"
    local libraries
    libraries=$(cd "$work/shlibs" && dpkg-shlibdeps -O "$root/usr/bin/litable" | sed 's/^shlibs:Depends=//')
    mkdir "$root/DEBIAN"
    cat > "$root/DEBIAN/control" <<CONTROL
Package: litable
Version: $version
Architecture: $(dpkg --print-architecture)
Maintainer: Litable <https://github.com/aprakasa/litable>
Homepage: https://github.com/aprakasa/litable
Section: database
Priority: optional
Depends: $libraries, $loaded
Recommends: xdg-desktop-portal | zenity | kdialog, fonts-noto-cjk
Description: A fast, native SQLite and Cloudflare D1 viewer and editor
CONTROL
    dpkg-deb --build --root-owner-group "$root" "dist/$package.deb"
}

case $target in
    *-windows-*) windows ;;
    *-apple-darwin) macos ;;
    *-linux-*) linux ;;
    *) echo "Unknown target: $target" >&2; exit 1 ;;
esac
ls -l dist
