# Voxel themes

Open **Settings → Appearance**. Select a theme to preview its palette and metadata, then choose **Apply theme**. The change takes effect immediately and is restored on the next launch. **Custom accent color** accepts a color picker or `#RRGGBB` input. **Custom rounding** overrides the theme with a value from 0 to 16 logical pixels. These settings are stored separately from the theme. **Restore default appearance** selects Voxel Dark and clears the overrides.

## Install, replace, export and delete a theme

- On desktop, select **Import theme** in Appearance or copy a TOML file into a theme directory and select **Refresh themes**. **Open themes folder** opens the writable directory in the system file manager.
- On Android, select **Import theme** and choose a TOML file from the Android file picker. The providers available in the picker depend on the device and installed apps. Imports are copied into Voxel's private app storage and work offline. Select **Export TOML** to choose a destination in the system picker.
- A preview appears after import. Choose **Apply theme** to activate it. The imported file can later be exported or deleted. Reimport a file with the same identifier to replace its contents after confirming. When you delete the active custom theme, Voxel restores Voxel Dark and turns off the two appearance overrides.
- Built-in identifiers are reserved. Themes beside the executable can be previewed and applied. Manage their original files in the system file manager. They are read-only in Voxel.

| Platform | Writable theme directory | Portable theme directory |
| --- | --- | --- |
| Windows | `%APPDATA%\voxel-dicom\themes` | `themes` beside the executable |
| Linux | `$XDG_CONFIG_HOME/voxel-dicom/themes` or `~/.config/voxel-dicom/themes` | `themes` beside the executable, or beside the AppImage |
| Flatpak | `~/.var/app/org.voxeldicom.Viewer/config/voxel-dicom/themes` when using the standard Flatpak configuration directory | `themes` beside the installed executable |
| Android | `filesDir/themes` inside Voxel's private storage | — |

The writable directory takes priority over the portable directory. Within each directory the first valid file in filename order wins. Voxel scans regular `.toml` files on startup and on refresh. Invalid and duplicate files are skipped and the reason is recorded in `voxel.log`. Files that Voxel imports are named `theme-<id>.toml` unless replacing a previously registered user file. If the selected theme becomes unavailable, Voxel uses Voxel Dark.

## Create a theme

Start from [custom-theme-example.toml](custom-theme-example.toml) and give it a unique identifier. Use UTF-8. Limit each file to 64 KiB.

| Section | Required | Optional |
| --- | --- | --- |
| `[metadata]` | `id`, `name`, `version = 1`, `dark = true` or `false` | `author`, `description` |
| `[colors]` | `background`, `surface`, `text`, `accent` | Other roles in the table below |
| `[style]` | — | `rounding` (0–16, default 6), `border_width` (0–4, default 1) |

An identifier has 1–64 lowercase ASCII letters, digits or hyphens and starts with a letter or digit. The name and author accept up to 128 characters each. Descriptions accept up to 1024 characters. The same file works on desktop and Android. Version 1 accepts additional fields for compatible extensions. Voxel rejects unsupported versions.

Every color uses six hexadecimal RGB digits after `#`. Optional roles are derived from the required colors or use the following fallbacks.

| Roles | Used for | Fallback when omitted |
| --- | --- | --- |
| `background`, `surface`, `surface_alt`, `overlay` | Main interface, panels and dialogs, alternate fills, menus | Alternate and overlay surfaces are blends of surface and text |
| `text`, `text_secondary`, `text_disabled` | Regular, secondary and disabled text | Blends of text and surface |
| `accent`, `accent_hover`, `accent_text` | Primary actions, their hover fill and foreground | Hover blends accent and text. Foreground starts with the background color |
| `border`, `separator` | Component outlines and separators | A blend of surface and text for both |
| `selection`, `selection_text` | Selected rows, controls and text | A blend of surface and accent, with the primary text color |
| `hover`, `active` | Hovered and pressed controls | Overlay and selection respectively |
| `success`, `warning`, `error`, `info` | Status feedback and tags | Accent, text, text and secondary text respectively |

Voxel uses a foreground with at least 4.5:1 contrast for primary accent actions and selection text. Choose high-contrast primary and secondary text colors for your surfaces, and inspect them in the preview.

## How themes are applied

The Rust `theme` module validates TOML, resolves sources, saves `appearance.toml` in the Voxel configuration directory and maps the effective palette to egui's standard widgets and custom painters. The egui style changes when the active palette, overrides or control size change. Android's Storage Access Framework reads and writes bounded byte arrays via `ContentResolver`. Android and desktop use the same Rust parser, validation and storage logic.

The medical canvas, pixel values, window/level, LUTs, measurements, annotations, orientation markers, segmentation colors and 3D rendering use their existing display settings. Themes only apply to the interface and the outer viewport frame.

## Built-in palettes and credits

| Family | Variants | Upstream project |
| --- | --- | --- |
| Voxel | Dark, Light | Voxel |
| Catppuccin | Latte, Frappé, Macchiato, Mocha | [Catppuccin](https://github.com/catppuccin/catppuccin) |
| Tokyo Night | Night, Storm, Day | [Enkia / Tokyo Night](https://github.com/tokyo-night/tokyo-night-vscode-theme) |
| Nord | Nord | [Arctic Ice Studio and Sven Greb](https://github.com/nordtheme/nord) |
| Dracula | Dracula | [Dracula Theme](https://github.com/dracula/dracula-theme) |
| Gruvbox | Dark, Light | [Pavel Pertsev](https://github.com/morhetz/gruvbox) and the [MIT-licensed Neovim palette](https://github.com/ellisonleao/gruvbox.nvim) |
| Rosé Pine | Rosé Pine, Moon, Dawn | [Rosé Pine](https://github.com/rose-pine/rose-pine-theme) |
| One Dark | One Dark | [GitHub / Atom](https://github.com/atom/one-dark-syntax) |
| Solarized | Dark, Light | [Ethan Schoonover](https://github.com/altercation/solarized) |

The palette adaptations are embedded in Voxel. The upstream MIT notices are in [THEME-LICENSES.md](THEME-LICENSES.md). The Rust TOML library is available under MIT or Apache-2.0. Theme management uses the existing egui and tempfile dependencies.
