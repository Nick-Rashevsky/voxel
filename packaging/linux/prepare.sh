#!/usr/bin/env bash
set -euo pipefail

dest="${1:?Payload directory required}"

mkdir -p "$dest"

install -Dm755 target/release/voxel-dicom \
    "$dest/voxel"

install -Dm644 \
    packaging/flatpak/org.voxeldicom.Viewer.desktop \
    "$dest/org.voxeldicom.Viewer.desktop"

install -Dm644 \
    platform/android/res/drawable-nodpi/voxel.png \
    "$dest/org.voxeldicom.Viewer.png"

while IFS= read -r file; do
    case "$file" in
        voxel|.universal|*.desktop|*.png)
            continue
            ;;
    esac

    src="$file"

    if [[ "$file" == "docs/FidelityFX-FSR-MIT.txt" ]]; then
        src="docs/licenses/FidelityFX-FSR-MIT.txt"
    fi

    install -Dm644 "$src" "$dest/$file"

done < packaging/linux/files.txt
