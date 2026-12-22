# Voxel

**Built by a physician. For physicians.**

![Version](https://img.shields.io/badge/version-1.1.0-14b8a6)
![License](https://img.shields.io/badge/license-GPL--3.0-blue)
![Windows](https://img.shields.io/badge/Windows-x64-0078D4)
![Linux](https://img.shields.io/badge/Linux-x64-FCC624)
![Android](https://img.shields.io/badge/Android-Beta-3DDC84)
![macOS](https://img.shields.io/badge/macOS-Beta-999999)
![Rust](https://img.shields.io/badge/built_with-Rust-DEA584)

English · [Русский](README_RU.md) · [Official website](https://nick-rashevsky.github.io/voxel/) · [Downloads](https://github.com/Nick-Rashevsky/voxel/releases/latest)

## About Voxel

Voxel is a free, open-source, cross-platform DICOM viewer designed around real clinical workflows.

Built with Rust and GPU-accelerated rendering, Voxel combines responsive image navigation, multiplanar reconstruction, advanced volume visualization and secure local study management in a unified interface.

## Features

- **DICOM viewer** — local files, directories, ZIP archives and PACS.
- **2D visualization** — responsive slice navigation and spatial synchronization.
- **MPR and MIP** — multiplanar reconstruction and maximum intensity projection.
- **3D volume rendering** — Basic and Advanced rendering engines.
- **CT tissue presets** — window-dependent visualization and Natural Bone rendering.
- **Measurements** — editable linear and angular measurements, including planar Caliper.
- **PACS integration** — progressive retrieval, local caching and study management.
- **Drag & Drop** — convenient series navigation across visualization modes.
- **Voxel Vault** — encrypted local study storage.
- **Anonymization** — export with identifying metadata removal.
- **Updates** — cryptographically signed desktop update manifests.
- **Privacy** — local-first architecture and offline viewing.

## What's new in 1.1.0

### Clinical Workflow Update

- Improved PACS retrieval and cache management.
- Planar Caliper measurements.
- Series drag and drop across visualization modes.
- Integrated keyboard shortcut reference.
- Natural Bone rendering.
- Expanded CT tissue presets.
- Experimental Android and macOS builds.

[Full release notes and upgrade guide](RELEASE_NOTES_EN.md)

## Downloads

| Platform | Architecture | Distribution | Status |
|---|---|---|---|
| Windows 10/11 | x86-64 | Installer | Stable |
| Linux Universal | x86-64 | TAR.ZST | Stable |
| Debian / Ubuntu | x86-64 | DEB | Stable |
| Fedora | x86-64 | RPM | Stable |
| Arch Linux | x86-64 | PKG.TAR.ZST | Stable |
| Android 8.0+ | ARM64 | APK | Experimental Beta |
| macOS 11.0+ | Apple Silicon | ZIP | Experimental Beta |

**[Download Voxel 1.1.0](https://github.com/Nick-Rashevsky/voxel/releases/tag/v1.1.0)**

Android and macOS builds have not completed physical-device acceptance testing. The macOS application is not notarized. See the release documentation before installation.

## System requirements

- Windows 10/11 or Linux x86-64 for stable desktop builds.
- Current graphics drivers supporting Vulkan, DirectX 12 (Windows) or OpenGL.
- X11 or Wayland graphical session on Linux.
- Memory requirements depend on the study and volume dimensions.

The Ryzen 3 4300U with Vega 5 and 16 GB RAM is a reference hardware target, not a validated minimum requirement.

## Installation and updates

1. Download a release and [verify its integrity and signature](docs/RELEASE.md).
2. Back up your settings and Voxel Vault before upgrading.
3. On Windows, run the x64 installer. Use the existing installation directory when upgrading.
4. On Linux, extract the Universal archive and run `./Voxel/voxel`, or install the appropriate native package.
5. Update native Linux packages using your package manager.

Voxel checks GitHub for updates at startup and through the About dialog. Downloads and installation remain optional. Offline viewing is supported.

## Documentation

- [Release notes](RELEASE_NOTES_EN.md)
- [Changelog](CHANGELOG.md)
- [Build from source](packaging/README.md)
- [Release verification](docs/RELEASE.md)
- [Anonymization limitations](docs/ANONYMIZATION.md)
- [Security policy](SECURITY.md)
- [Report an issue](https://github.com/Nick-Rashevsky/voxel/issues)

## Medical disclaimer

**Voxel is experimental medical imaging software. It is not intended for independent use as a certified diagnostic device.**

Software stability does not imply medical certification.

Anonymization removes supported identifying metadata, but information embedded in image pixels may still identify a patient.

## Support the project

Voxel is developed independently by Voxel Lab. If you find the project useful, consider supporting its development.

[![Boosty](https://img.shields.io/badge/Support-Boosty-F15F2C?style=for-the-badge)](https://boosty.to/nick_rashevsky)
[![DonationAlerts](https://img.shields.io/badge/Support-DonationAlerts-F59C07?style=for-the-badge)](https://www.donationalerts.com/r/nick_rashevsky)

You can also support Voxel by reporting bugs, sharing feedback and starring the repository.

## License

Voxel is distributed under the [GNU General Public License v3.0 only](LICENSE).

See [third-party notices](THIRD_PARTY_LICENSES), `licenses/third-party.zip` and the corresponding source materials attached to each release.

---

© 2026 Nick Rashevsky · Voxel Lab

**Built by a physician. For physicians.**
