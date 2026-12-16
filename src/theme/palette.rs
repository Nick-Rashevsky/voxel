use eframe::egui::Color32;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub(crate) const MAX_BYTES: usize = 64 * 1024;
const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Color(pub Color32);

impl Color {
    pub fn parse(hex: &str) -> Option<Self> {
        let digits = hex.strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let rgb = u32::from_str_radix(digits, 16).ok()?;
        Some(Self(Color32::from_rgb(
            (rgb >> 16) as u8,
            (rgb >> 8) as u8,
            rgb as u8,
        )))
    }

    pub fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.0.r(), self.0.g(), self.0.b())
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?)
            .ok_or_else(|| serde::de::Error::custom("expected #RRGGBB"))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Metadata {
    pub id: String,
    pub name: String,
    pub author: Option<String>,
    pub description: Option<String>,
    pub version: u32,
    pub dark: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Theme {
    pub metadata: Metadata,
    colors: Colors,
    #[serde(default)]
    style: Style,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Colors {
    background: Color,
    surface: Color,
    text: Color,
    accent: Color,
    surface_alt: Option<Color>,
    overlay: Option<Color>,
    text_secondary: Option<Color>,
    text_disabled: Option<Color>,
    accent_hover: Option<Color>,
    accent_text: Option<Color>,
    border: Option<Color>,
    separator: Option<Color>,
    selection: Option<Color>,
    selection_text: Option<Color>,
    hover: Option<Color>,
    active: Option<Color>,
    success: Option<Color>,
    warning: Option<Color>,
    error: Option<Color>,
    info: Option<Color>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Style {
    rounding: f32,
    border_width: f32,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            rounding: 6.0,
            border_width: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Palette {
    pub background: Color32,
    pub surface: Color32,
    pub surface_alt: Color32,
    pub overlay: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    pub text_disabled: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_text: Color32,
    pub border: Color32,
    pub separator: Color32,
    pub selection: Color32,
    pub selection_text: Color32,
    pub hover: Color32,
    pub active: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub error: Color32,
    pub info: Color32,
    pub rounding: f32,
    pub border_width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    TooLarge,
    Utf8,
    Format,
    Version,
    Metadata,
    Style,
    BuiltIn,
    Conflict,
    Io,
    Unavailable,
}

impl Error {
    pub fn reason(self) -> &'static str {
        match self {
            Self::TooLarge => "size",
            Self::Utf8 => "utf8",
            Self::Format => "toml_or_color",
            Self::Version => "version",
            Self::Metadata => "metadata",
            Self::Style => "style",
            Self::BuiltIn => "builtin_id",
            Self::Conflict => "conflict",
            Self::Io => "io",
            Self::Unavailable => "directory",
        }
    }
}

impl Theme {
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::TooLarge);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::Utf8)?;
        #[derive(Deserialize)]
        struct Header {
            metadata: Version,
        }
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        let header: Header = toml::from_str(text).map_err(|_| Error::Format)?;
        if header.metadata.version != VERSION {
            return Err(Error::Version);
        }
        let theme: Self = toml::from_str(text).map_err(|_| Error::Format)?;
        let metadata = &theme.metadata;
        if !valid_id(&metadata.id)
            || !valid_text(&metadata.name, 128)
            || metadata
                .author
                .as_ref()
                .is_some_and(|author| !valid_text(author, 128))
            || metadata.description.as_ref().is_some_and(|description| {
                description.chars().count() > 1024
                    || description.chars().any(|c| c.is_control() && c != '\n')
            })
        {
            return Err(Error::Metadata);
        }
        if !(0.0..=16.0).contains(&theme.style.rounding)
            || !(0.0..=4.0).contains(&theme.style.border_width)
        {
            return Err(Error::Style);
        }
        Ok(theme)
    }

    pub fn palette(&self) -> Palette {
        let colors = &self.colors;
        let background = colors.background.0;
        let surface = colors.surface.0;
        let text = colors.text.0;
        let accent = colors.accent.0;
        let overlay = colors
            .overlay
            .map_or(surface.lerp_to_gamma(text, 0.1), |c| c.0);
        let selection = colors
            .selection
            .map_or(surface.lerp_to_gamma(accent, 0.25), |c| c.0);
        let secondary = colors
            .text_secondary
            .map_or(text.lerp_to_gamma(surface, 0.22), |c| c.0);
        let border = colors
            .border
            .map_or(surface.lerp_to_gamma(text, 0.25), |c| c.0);
        Palette {
            background,
            surface,
            surface_alt: colors
                .surface_alt
                .map_or_else(|| surface.lerp_to_gamma(text, 0.06), |c| c.0),
            overlay,
            text,
            text_secondary: secondary,
            text_disabled: colors
                .text_disabled
                .map_or(text.lerp_to_gamma(surface, 0.4), |c| c.0),
            accent,
            accent_hover: colors
                .accent_hover
                .map_or(accent.lerp_to_gamma(text, 0.16), |c| c.0),
            accent_text: readable_on(colors.accent_text.map_or(background, |c| c.0), accent),
            border,
            separator: colors.separator.map_or(border, |c| c.0),
            selection,
            selection_text: readable_on(colors.selection_text.map_or(text, |c| c.0), selection),
            hover: colors.hover.map_or(overlay, |c| c.0),
            active: colors.active.map_or(selection, |c| c.0),
            success: colors.success.map_or(accent, |c| c.0),
            warning: colors.warning.map_or(text, |c| c.0),
            error: colors.error.map_or(text, |c| c.0),
            info: colors.info.map_or(secondary, |c| c.0),
            rounding: self.style.rounding,
            border_width: self.style.border_width,
        }
    }
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_text(value: &str, max_chars: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= max_chars
        && !value.chars().any(char::is_control)
}

pub(crate) fn contrast(foreground: Color32, background: Color32) -> f32 {
    fn luminance(color: Color32) -> f32 {
        let [red, green, blue] = [color.r(), color.g(), color.b()].map(|channel| {
            let channel = f32::from(channel) / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * red + 0.7152 * green + 0.0722 * blue
    }
    let foreground = luminance(foreground);
    let background = luminance(background);
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}

pub(crate) fn readable_on(preferred: Color32, fill: Color32) -> Color32 {
    if contrast(preferred, fill) >= 4.5 {
        preferred
    } else if contrast(Color32::BLACK, fill) >= contrast(Color32::WHITE, fill) {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

impl Palette {
    pub fn accent_foreground(self, fill: Color32) -> Color32 {
        readable_on(self.accent_text, fill)
    }
}
