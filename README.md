# Voxel

English · [Русский](README_RU.md) · [Releases](https://github.com/Nick-Rashevsky/voxel/releases)

Voxel is a desktop DICOM viewer for local files, ZIP archives and PACS.
Review linked slices, take measurements, explore multiplanar reconstructions
and switch between Basic and Advanced volume rendering. Voxel Vault stores
encrypted studies. Export can remove identifying metadata, but text in pixels
can still identify a patient. [Review limitations](docs/ANONYMIZATION.md).

**Experimental version. Not intended for independent use as a certified diagnostic
device.** Software stability does not imply medical certification.

## 1.1.0 • Clinical Workflow Update

[Release notes and upgrade guide](RELEASE_NOTES_EN.md) cover progressive PACS retrieval, recent study cleanup, planar Caliper, series drag and drop, keyboard help, Natural Bone and windowed CT tissue presets. The hardware targets remain unchanged. Back up the 1.0.0 profile and Vault. Beta settings stay separate. Use the system package manager for native Linux packages.

## Installation

Target platforms are Windows 10/11 and Linux on x86-64. Use a current graphics
driver with Vulkan, DirectX 12 (Windows) or OpenGL support. Linux needs a
graphical session (X11 or Wayland). Memory needs depend on the volume. The
Ryzen 3 4300U with Vega 5 and 16 GB is a planned reference system, not a
validated minimum. See the [release report](RELEASE_1.0_REPORT.md) for tested limits.

1. Choose a signed release and [verify it](docs/RELEASE.md). Back up your settings
   and Vault before upgrading. Keep studies outside the application directory.
2. On Windows run the x64 setup as your normal user. For upgrades use the
   existing installation directory. Uninstall via Installed apps.
3. On Linux extract the linux-x64.tar.zst with GNU tar and zstd in a private,
   empty directory under your home. Run `./Voxel/voxel`. No compiler is needed.
4. About checks for updates manually. A background check contacts GitHub at
   startup. Downloads and installation are optional. Offline viewing still works.

[Build from source](packaging/README.md) · [Changes](CHANGELOG.md) · [Security](SECURITY.md)

© 2026 Nick Rashevsky · Voxel Lab · [GPL-3.0-only](LICENSE).
See [third-party notices](THIRD_PARTY_LICENSES) and licenses/third-party.zip.
