use eframe::egui::*;

use super::{
    palette::{Palette, readable_on},
    presets::DEFAULT_PALETTE,
};

fn palette_id() -> Id {
    Id::new("voxel-ui-palette")
}

pub(crate) fn chrome(ctx: &Context) -> Palette {
    ctx.data(|data| data.get_temp(palette_id()))
        .unwrap_or(*DEFAULT_PALETTE)
}

pub(crate) fn apply(ctx: &Context, palette: Palette, dark: bool, touch: bool) {
    let mode = if dark { Theme::Dark } else { Theme::Light };
    let mut style = (*ctx.style_of(mode)).clone();
    style.visuals = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let visuals = &mut style.visuals;
    visuals.weak_text_color = Some(palette.text_secondary);
    visuals.error_fg_color = palette.error;
    visuals.warn_fg_color = palette.warning;
    visuals.hyperlink_color = palette.accent;
    visuals.panel_fill = palette.background;
    visuals.window_fill = palette.surface;
    visuals.extreme_bg_color = if dark {
        palette.background.lerp_to_gamma(Color32::BLACK, 0.45)
    } else {
        palette.surface
    };
    visuals.text_edit_bg_color = Some(visuals.extreme_bg_color);
    visuals.faint_bg_color = palette.surface_alt;
    visuals.code_bg_color = palette.surface_alt;
    visuals.selection.bg_fill = palette.selection;
    visuals.selection.stroke = Stroke::new(1.0_f32, palette.selection_text);
    let radius = CornerRadius::same(palette.rounding.round() as u8);
    visuals.window_corner_radius = radius;
    visuals.menu_corner_radius = radius;
    visuals.window_stroke = Stroke::new(palette.border_width, palette.border);
    for (widget, fill, border) in [
        (
            &mut visuals.widgets.noninteractive,
            palette.surface,
            palette.separator,
        ),
        (
            &mut visuals.widgets.inactive,
            palette.surface_alt,
            palette.border,
        ),
        (&mut visuals.widgets.hovered, palette.hover, palette.info),
        (&mut visuals.widgets.active, palette.active, palette.accent),
        (&mut visuals.widgets.open, palette.overlay, palette.accent),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(palette.border_width, border);
        widget.fg_stroke = Stroke::new(1.2_f32, readable_on(palette.text, fill));
        widget.corner_radius = radius;
        widget.expansion = 0.0;
    }
    style.spacing.item_spacing = vec2(7.0, 5.0);
    style.spacing.button_padding = vec2(10.0, 5.0);
    style.spacing.interact_size = vec2(38.0, 31.0);
    style.spacing.slider_width = 180.0;
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(12.0));
    if touch {
        style.spacing.interact_size.y = 42.0;
        style.spacing.button_padding = vec2(13.0, 9.0);
        style.spacing.item_spacing = vec2(8.0, 7.0);
    }
    ctx.set_style_of(mode, style);
    ctx.set_theme(mode);
    ctx.data_mut(|data| data.insert_temp(palette_id(), palette));
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{palette::Theme as Document, presets};

    #[test]
    fn applies_every_preset_to_panels_dialogs_and_controls() {
        let ctx = Context::default();
        for (index, (_, bytes)) in presets::iter().enumerate() {
            let theme = Document::parse(bytes).unwrap();
            let palette = theme.palette();
            let touch = index % 2 == 0;
            apply(&ctx, palette, theme.metadata.dark, touch);
            for _ in 0..2 {
                let _ = ctx.run(RawInput::default(), |ctx| {
                    let style = ctx.style();
                    assert_eq!(chrome(ctx), palette);
                    assert_eq!(style.visuals.dark_mode, theme.metadata.dark);
                    assert_eq!(style.visuals.window_fill, palette.surface);
                    assert_eq!(style.visuals.panel_fill, palette.background);
                    assert_eq!(style.visuals.text_color(), palette.text);
                    assert_eq!(style.visuals.selection.bg_fill, palette.selection);
                    assert_eq!(style.visuals.selection.stroke.color, palette.selection_text);
                    assert_eq!(style.visuals.menu_corner_radius.nw, palette.rounding as u8);
                    assert_eq!(
                        style.spacing.interact_size.y,
                        if touch { 42.0 } else { 31.0 }
                    );
                    CentralPanel::default().show(ctx, |ui| {
                        ui.label("Voxel");
                        let mut text = String::new();
                        ui.text_edit_singleline(&mut text);
                        let _ = ui.button("Example");
                    });
                    Modal::new(Id::new("appearance-modal-test")).show(ctx, |ui| {
                        ComboBox::from_id_salt("example")
                            .selected_text("Menu")
                            .show_ui(ui, |ui| {
                                ui.label("Choice");
                            });
                    });
                });
            }
        }
    }
}
