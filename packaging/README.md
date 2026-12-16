# Packaging Voxel 0.9 Public Beta 2

Use the release build with the `jpeg-ls` feature for each platform. The installer recipes consume staged binaries and runtime files.

- **Windows x64**. Place the executable as `Voxel.exe` in the payload, along with its C++ runtime DLLs, the release README and `licenses/third-party.zip`. Run NSIS with the absolute paths to the payload, the output EXE and `assets/voxel.ico` as `PAYLOAD`, `OUTPUT` and `ICON`.
- **Linux x86-64**. Stage the ELF under `usr/lib/voxel/voxel-dicom`, the launcher under `usr/bin/voxel`, and the desktop entry, icon and documentation under `usr/share`. The RPM spec and PKGBUILD read the staging root from `VOXEL_PAYLOAD`. Set the minimum glibc version from the ELF symbol requirements through the `voxel_glibc` RPM macro or `VOXEL_GLIBC` for Arch. For Debian, use the same staged files with the package control metadata and `dpkg-deb`.
- **AppImage x86-64**. Use the same Linux payload. Install `linux/AppRun` as an executable at the AppDir root and link the Voxel desktop entry, icon and `.DirIcon` there. Run `ARCH=x86_64 appimagetool --runtime-file /path/to/runtime-x86_64 Voxel.AppDir Voxel-0.9.0-beta.2-linux-x86_64.AppImage`.
- **Android ARM64**. Build with `cargo build --locked --release --lib --features jpeg-ls --target aarch64-linux-android` and Android NDK r28 or newer for API 26. Package the manifest, Java activity and resources from `platform/android` with the Android SDK. Store the native libraries uncompressed and use `zipalign -P 16` before signing. An update must retain the application ID and signing certificate with a higher version code.

Dependency license notices accompany each binary package. Include `linux/Cantarell-OFL.txt` in the Linux notices for the font embedded in the Wayland decorations. Voxel Desktop is GPL-3.0-only. Package LICENSE, THIRD_PARTY_LICENSES, licenses/third-party.zip, CHANGELOG.md, Voxel.md, README.md, docs/ANONYMIZATION.md and the theme and Vault documentation.
