use crate::{i18n::tr, measure::Tool};
use eframe::egui::*;

pub const BUTTONS: [PointerButton; 3] = [
    PointerButton::Primary,
    PointerButton::Middle,
    PointerButton::Secondary,
];

pub fn label(button: PointerButton) -> &'static str {
    match button {
        PointerButton::Primary => tr("Левая кнопка", "Left button"),
        PointerButton::Middle => tr("Средняя кнопка", "Middle button"),
        _ => tr("Правая кнопка", "Right button"),
    }
}

pub struct MouseTools {
    tools: [Tool; 3],
    icons: [TextureHandle; 3],
}

#[derive(Clone, Copy)]
pub struct Gesture {
    pub tool: Tool,
    pub button: PointerButton,
    pub pressed: bool,
}

impl Gesture {
    pub fn dragged(self, response: &Response, tool: Tool) -> bool {
        self.tool == tool && response.dragged_by(self.button)
    }

    pub fn opens_context_menu(self) -> bool {
        self.button != PointerButton::Secondary
            || !matches!(self.tool, Tool::Angle | Tool::Cobb | Tool::Hu)
    }
}

impl MouseTools {
    pub fn new(ctx: &Context) -> Self {
        Self {
            tools: [Tool::Scroll, Tool::Pan, Tool::WindowLevel],
            icons: Self::icons(ctx),
        }
    }

    pub fn refresh_icons(&mut self, ctx: &Context) {
        self.icons = Self::icons(ctx);
    }

    fn icons(ctx: &Context) -> [TextureHandle; 3] {
        let colors = crate::theme::chrome(ctx);
        std::array::from_fn(|index| {
            let [w, h] = [28, 36];
            let mut image = ColorImage::filled([w, h], Color32::TRANSPARENT);
            for y in 0..h {
                for x in 0..w {
                    let x = x as i32;
                    let y = y as i32;
                    let dx = x - x.clamp(8, 19);
                    let dy = y - y.clamp(8, 27);
                    let distance = dx * dx + dy * dy;
                    if distance > 36 {
                        continue;
                    }
                    let top_button = (5..=15).contains(&y)
                        && match index {
                            0 => (5..=10).contains(&x),
                            1 => (12..=15).contains(&x),
                            _ => (17..=22).contains(&x),
                        };
                    let color = if top_button {
                        colors.accent
                    } else if distance >= 20 || y == 17 {
                        colors.text
                    } else {
                        colors.surface_alt
                    };
                    image[(x as usize, y as usize)] = color;
                }
            }
            ctx.load_texture(
                format!("mouse-button-{index}"),
                image,
                TextureOptions::LINEAR,
            )
        })
    }

    pub fn get(&self, button: PointerButton) -> Tool {
        self.tools[BUTTONS
            .iter()
            .position(|candidate| *candidate == button)
            .unwrap()]
    }

    pub fn set(&mut self, button: PointerButton, tool: Tool) {
        self.tools[BUTTONS
            .iter()
            .position(|candidate| *candidate == button)
            .unwrap()] = tool;
    }

    pub fn gesture(&self, response: &Response, available: impl Fn(Tool) -> bool) -> Gesture {
        let event_button = BUTTONS.into_iter().find(|&button| {
            response.dragged_by(button)
                || response.drag_stopped_by(button)
                || response.clicked_by(button)
                || (response.contains_pointer()
                    && response
                        .ctx
                        .input(|input| input.pointer.button_down(button)))
        });
        let button = event_button.unwrap_or(PointerButton::Primary);
        let tool = self.get(button);
        let context_only =
            button == PointerButton::Secondary && response.ctx.input(|input| input.modifiers.shift);
        Gesture {
            tool: if context_only {
                Tool::Idle
            } else if available(tool) {
                tool
            } else if button == PointerButton::Primary {
                Tool::Scroll
            } else {
                Tool::Idle
            },
            button,
            pressed: event_button.is_some(),
        }
    }

    pub fn atoms(&self, text: impl Into<WidgetText>, tools: &[Tool]) -> Atoms<'static> {
        let mut atoms = Atoms::new(text.into());
        for ((tool, icon), button) in self.tools.iter().zip(&self.icons).zip(BUTTONS) {
            if tools.contains(tool) {
                atoms.push_right(Image::new((icon.id(), vec2(12.0, 15.5))).alt_text(label(button)));
            }
        }
        atoms
    }
}
