mod egui_adapter;
mod manager;
mod palette;
mod presets;

pub(crate) use egui_adapter::{apply, chrome};
#[cfg(not(target_os = "android"))]
pub(crate) use manager::read_theme;
pub(crate) use manager::{Import, Manager, Replacement, Source};
#[cfg(target_os = "android")]
pub(crate) use palette::MAX_BYTES;
pub(crate) use palette::{Color, Error, Palette, readable_on};
pub(crate) use presets::GROUPS;
