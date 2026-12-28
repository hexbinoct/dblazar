#!/bin/sh
# Packs a built binary into target/dist: a .tar.gz for any distribution and a .deb.
#   packaging/linux/package.sh <label> <binary>      label: v0.2.0, or anything for a test build
set -eu
label="$1"
binary="$2"
cd "$(dirname "$0")/../.."
here=packaging/linux
icon=apps/dblazar/assets/dblazar-256.png
name="dblazar-$label-linux-x64"
dist="$PWD/target/dist"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$dist"

# ---- .tar.gz
tree="$work/$name"
install -Dm755 "$binary" "$tree/dblazar"
install -m755 $here/install.sh "$tree/"
install -m644 $here/dblazar.desktop LICENSE README.md "$tree/"
install -m644 $icon "$tree/dblazar.png"
tar -C "$work" --owner=0 --group=0 --numeric-owner -czf "$dist/$name.tar.gz" "$name"

# ---- .deb
case "$label" in
    v[0-9]*) version="${label#v}" ;;
    *) version="0~$label" ;;
esac
deb="$work/deb"
install -Dm755 "$binary" "$deb/usr/bin/dblazar"
install -Dm644 $here/dblazar.desktop "$deb/usr/share/applications/dblazar.desktop"
install -Dm644 $icon "$deb/usr/share/icons/hicolor/256x256/apps/dblazar.png"
install -Dm644 LICENSE "$deb/usr/share/doc/dblazar/copyright"
glibc="$(objdump -T "$binary" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -n 1 | cut -d_ -f2)"
mkdir "$deb/DEBIAN"
# Only libc and libgcc are linked (OpenSSL is built in); the windowing and graphics libraries are loaded at
# run time, so nothing but this list would tell apt about them.
cat > "$deb/DEBIAN/control" <<EOF
Package: dblazar
Version: $version
Architecture: amd64
Maintainer: DBlazar <hexbinoct@users.noreply.github.com>
Homepage: https://github.com/hexbinoct/dblazar
Section: database
Priority: optional
Installed-Size: $(du -sk "$deb/usr" | cut -f1)
Depends: libc6 (>= $glibc), libgcc-s1, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libegl1, libvulkan1
Recommends: mesa-vulkan-drivers, xdg-desktop-portal, gnome-keyring | kwalletd6 | libkf5wallet-bin | keepassxc
Suggests: postgresql-client
Description: fast desktop SQL IDE for SQL Server, PostgreSQL and SQLite
 Query tabs with their own sessions, scope-aware autocomplete and a result
 grid that scrolls a million rows smoothly.
EOF
dpkg-deb --root-owner-group --build "$deb" "$dist/$name.deb" > /dev/null

cd "$dist"
for f in "$name.tar.gz" "$name.deb"; do
    sha256sum "$f" > "$f.sha256"
    cat "$f.sha256"
done
