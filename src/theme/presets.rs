use std::sync::LazyLock;

use super::palette::{Palette, Theme};

const PRESETS: &[(&str, &[u8])] = &[
    (
        "Voxel",
        include_bytes!("../../assets/themes/voxel-dark.toml"),
    ),
    (
        "Voxel",
        include_bytes!("../../assets/themes/voxel-light.toml"),
    ),
    (
        "Catppuccin",
        include_bytes!("../../assets/themes/catppuccin-latte.toml"),
    ),
    (
        "Catppuccin",
        include_bytes!("../../assets/themes/catppuccin-frappe.toml"),
    ),
    (
        "Catppuccin",
        include_bytes!("../../assets/themes/catppuccin-macchiato.toml"),
    ),
    (
        "Catppuccin",
        include_bytes!("../../assets/themes/catppuccin-mocha.toml"),
    ),
    (
        "Tokyo Night",
        include_bytes!("../../assets/themes/tokyo-night.toml"),
    ),
    (
        "Tokyo Night",
        include_bytes!("../../assets/themes/tokyo-night-storm.toml"),
    ),
    (
        "Tokyo Night",
        include_bytes!("../../assets/themes/tokyo-night-day.toml"),
    ),
    ("Nord", include_bytes!("../../assets/themes/nord.toml")),
    (
        "Dracula",
        include_bytes!("../../assets/themes/dracula.toml"),
    ),
    (
        "Gruvbox",
        include_bytes!("../../assets/themes/gruvbox-dark.toml"),
    ),
    (
        "Gruvbox",
        include_bytes!("../../assets/themes/gruvbox-light.toml"),
    ),
    (
        "Rosé Pine",
        include_bytes!("../../assets/themes/rose-pine.toml"),
    ),
    (
        "Rosé Pine",
        include_bytes!("../../assets/themes/rose-pine-moon.toml"),
    ),
    (
        "Rosé Pine",
        include_bytes!("../../assets/themes/rose-pine-dawn.toml"),
    ),
    (
        "One Dark",
        include_bytes!("../../assets/themes/one-dark.toml"),
    ),
    (
        "Solarized",
        include_bytes!("../../assets/themes/solarized-dark.toml"),
    ),
    (
        "Solarized",
        include_bytes!("../../assets/themes/solarized-light.toml"),
    ),
];

pub(crate) const GROUPS: &[&str] = &[
    "Voxel",
    "Catppuccin",
    "Tokyo Night",
    "Nord",
    "Dracula",
    "Gruvbox",
    "Rosé Pine",
    "One Dark",
    "Solarized",
];

pub(crate) fn iter() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    PRESETS.iter().copied()
}

pub(crate) static DEFAULT_PALETTE: LazyLock<Palette> = LazyLock::new(|| {
    Theme::parse(PRESETS[0].1)
        .expect("embedded Voxel Dark theme")
        .palette()
});
