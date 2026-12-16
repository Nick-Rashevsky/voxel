# Voxel Desktop 0.9.0-beta.2

An experimental medical imaging viewer for Windows and Linux. Not intended for independent use as a certified diagnostic device. See Voxel.md, CHANGELOG.md and docs/ANONYMIZATION.md before use.

## Install on x86-64

* Windows 10/11 — run Voxel-0.9.0-beta.2-windows-x64-setup.exe, or unpack the portable ZIP and run Voxel.exe next to both runtime DLLs.
* Arch Linux — run `sudo pacman -U ./voxel-dicom-0.9.0beta2-1-x86_64.pkg.tar.zst`.
* Portable Linux — extract the linux-x64.tar.zst archive and launch ./voxel in its directory. This archive cannot be installed by pacman.

Use a separate test profile and a backed-up test Vault. Avoid opening a modified Vault with older versions. Verify SHA-256 before installation. These prerelease builds are unsigned.

## Development

Use Rust 1.88 or later, CMake, a C/C++ compiler and standard platform development packages. Build with `cargo build --locked --release --features jpeg-ls --bin voxel-dicom`. Run `cargo test --locked --release --features jpeg-ls --bin voxel-dicom`. Set VOXEL_DEVELOPER=1 for manual rendering controls. See packaging/README.md for staging.

## License

Voxel Desktop © 2026 Nick Rashevsky, GPL-3.0-only. See LICENSE and THIRD_PARTY_LICENSES. Third-party notices are in licenses/third-party.zip.
