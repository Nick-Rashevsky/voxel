# Voxel 1.1.1 — Viewer Refinement Update

- Windows and Linux try Vulkan first. Select Graphics API in rendering settings and restart. Windows can fall back to DirectX 12 and OpenGL, Linux to OpenGL. Check About for the active adapter. OpenGL has limited hardware 3D support.
- Press **I** or use the context menu to invert a monochrome pane without changing stored values or window settings. For DX, CR, MG and DR the higher-contrast Invert button replaces the thickness control.
- Rotate flat MPR and MPR+3D views independently. Measurements stay in patient coordinates. The 3D camera stays in place.

On an Intel UHD 730 with 8 GB of single-channel RAM the owner found Advanced Balanced responsive and Ultra acceptable in the accepted beta. No FPS measurements were taken.

Android 8+ ARM64 and macOS 11+ Apple Silicon remain experimental. The Android test certificate differs from the previous APK. Back up data before reinstalling. The Mac build has an ad hoc signature only, without Developer ID or notarization. Neither platform was tested on a physical device for this release. See [limitations](KNOWN_ISSUES.md).

## Installation and upgrades

Use Windows 10/11 or Linux x86-64 with current graphics drivers. Memory requirements depend on volume size. Back up settings and Vault before upgrading. Voxel reuses the 1.1.0 profile and leaves Beta settings separate. Once released, confirm the verified Windows installer, use the built-in updater for eligible Linux Universal installations or use your package manager for DEB/RPM/Arch. Keep the installation method consistent.

GPL-3.0-only. Not intended for independent use as a certified diagnostic device. No medical certification, clinical validation or diagnostic accuracy is claimed. Check for identifiers embedded in pixels before sharing images.
