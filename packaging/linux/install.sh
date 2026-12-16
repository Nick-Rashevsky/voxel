#!/usr/bin/env bash
set -euo pipefail

src="${1:?Source payload required}"
dest="${2:?Destination required}"
app="org.voxeldicom.Viewer"

install -Dm755 "$src/voxel" \
    "$dest/usr/bin/voxel"

install -Dm644 "$src/$app.desktop" \
    "$dest/usr/share/applications/$app.desktop"

install -Dm644 "$src/$app.png" \
    "$dest/usr/share/icons/hicolor/256x256/apps/$app.png"

for file in LICENSE THIRD_PARTY_LICENSES; do
    install -Dm644 "$src/$file" \
        "$dest/usr/share/licenses/voxel/$file"
done

install -Dm644 "$src/licenses/third-party.zip" \
    "$dest/usr/share/licenses/voxel/third-party.zip"

install -d "$dest/usr/share/doc/voxel"
cp -r "$src/docs/." "$dest/usr/share/doc/voxel/"

for file in README.md README_RU.md CHANGELOG.md Voxel.md; do
    install -m644 "$src/$file" \
        "$dest/usr/share/doc/voxel/$file"
done

test ! -e "$dest/usr/bin/.universal"
