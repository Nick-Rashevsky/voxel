#!/usr/bin/env bash
set -euo pipefail

version="${1:?Version required}"
payload="${2:?Payload required}"
output="${3:-dist}"

mkdir -p "$output"
root="$(mktemp -d)"
trap 'rm -rf "$root"' EXIT

bash packaging/linux/install.sh "$payload" "$root"

mkdir -p "$root/DEBIAN"

cat > "$root/DEBIAN/control" <<EOF
Package: voxel
Version: ${version}-1
Section: graphics
Priority: optional
Architecture: amd64
Maintainer: Nick Rashevsky
Depends: libc6 (>= 2.35), libstdc++6, libgcc-s1, libvulkan1, libx11-6, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libfontconfig1, libegl1, libgl1
Recommends: mesa-vulkan-drivers
Conflicts: voxel-dicom
Replaces: voxel-dicom
Provides: voxel-dicom
Homepage: https://github.com/Nick-Rashevsky/voxel
Description: GPU-accelerated cross-platform DICOM viewer
 Voxel is an independent open-source medical imaging viewer.
 Supports DICOM, MPR, MIP, PACS and volume rendering.
 Experimental software without medical certification.
EOF

install -Dm644 "$payload/LICENSE" \
    "$root/usr/share/doc/voxel/copyright"

dpkg-deb --root-owner-group -Zxz --build "$root" \
    "$output/voxel_${version}-1_amd64.deb"
