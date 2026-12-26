use super::*;

use crate::i18n::{APP_NAME, VERSION};
const GITHUB: Option<&str> = Some(env!("CARGO_PKG_REPOSITORY"));
const BOOSTY: &str = "https://boosty.to/nick_rashevsky";
const DONATIONS: &str = "https://www.donationalerts.com/r/nick_rashevsky";
const GPL: &str = include_str!("../../../LICENSE");
const NOTICES: &str = include_str!("../../../THIRD_PARTY_LICENSES");

fn headline() -> &'static str {
    tr(
        "Создан врачом. Для врачей.",
        "Built by a physician. For physicians.",
    )
}
fn warning() -> &'static str {
    tr(
        "Экспериментальная версия. Не предназначена для самостоятельного использования в качестве сертифицированного диагностического средства.",
        "Experimental version. Not intended for independent use as a certified diagnostic device.",
    )
}

fn system_info(engine: EngineVersion, backend: &str) -> String {
    // Whitelist only immutable platform facts and public renderer options.
    let api = match backend {
        "Vulkan" | "DX12" | "Metal" | "OpenGL" | "GL" | "CPU" | "D3D12" | "DirectX 12" => backend,
        _ => "wgpu",
    };
    format!(
        "{APP_NAME} {VERSION}\nOS {} / {}\nGraphics {api}\nEngine preference {}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        engine.label()
    )
}

fn link(ui: &mut Ui, name: &str, url: Option<&str>) {
    let response = ui.add_enabled(url.is_some(), Button::new(name));
    if let Some(url) = url {
        if response.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url))
        }
    } else {
        response.on_disabled_hover_text(tr("Адрес пока не задан", "Address not configured yet"));
    }
}

pub(super) fn show(ui: &mut Ui, viewer: &Viewer) {
    let palette = theme::chrome(ui.ctx());
    let icon_id = ui.id().with("about-voxel-logo");
    let icon = ui
        .ctx()
        .data_mut(|d| d.get_temp::<TextureHandle>(icon_id))
        .or_else(|| {
            let png = include_bytes!("../../../platform/android/res/drawable-nodpi/voxel.png");
            let bytes = image::load_from_memory(png).ok()?.into_rgba8();
            let image = ColorImage::from_rgba_unmultiplied(
                [bytes.width() as usize, bytes.height() as usize],
                bytes.as_raw(),
            );
            let tex = ui
                .ctx()
                .load_texture("voxel-about", image, TextureOptions::LINEAR);
            ui.ctx().data_mut(|d| d.insert_temp(icon_id, tex.clone()));
            Some(tex)
        });
    ui.add_space(6.);
    ui.horizontal_wrapped(|ui| {
        if let Some(tex) = icon {
            ui.image((tex.id(), vec2(56., 56.)));
        }
        ui.vertical(|ui| {
            ui.heading(window_title());
            ui.colored_label(palette.accent, "Voxel Lab");
        });
    });
    ui.add_space(8.);
    ui.strong(headline());
    ui.label(tr("Независимый кроссплатформенный DICOM-просмотрщик, созданный с акцентом на производительность, удобство работы и доступность современных инструментов медицинской визуализации",
        "An independent cross-platform DICOM viewer focused on performance, ease of use and access to modern medical imaging tools."));
    ui.add_space(8.);
    ui.horizontal_wrapped(|ui| {
        link(ui, "GitHub", GITHUB);
        link(ui, tr("Поставить звезду Voxel", "Star Voxel"), GITHUB);
        let issues = GITHUB.map(|s| format!("{s}/issues/new/choose"));
        link(
            ui,
            tr("Сообщить об ошибке", "Report a bug"),
            issues.as_deref(),
        );
        link(
            ui,
            tr("Поддержать Voxel · Boosty", "Support Voxel · Boosty"),
            Some(BOOSTY),
        );
        link(ui, "DonationAlerts", Some(DONATIONS));
        link(
            ui,
            tr("Предложить улучшение", "Suggest a feature"),
            Some(concat!(
                env!("CARGO_PKG_REPOSITORY"),
                "/issues/new?template=feature.md"
            )),
        );
        link(
            ui,
            tr("История изменений", "Changelog"),
            Some(concat!(env!("CARGO_PKG_REPOSITORY"), "/releases")),
        );
    });
    #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
    crate::update::about(ui);
    ui.label(format!("{} · {}", viewer.graphics_active, viewer.graphics_gpu));
    if viewer.graphics_session.fallback.is_some() {
        ui.label(format!("{} · {}", tr("Резервный API, запрошен", "Fallback, requested"), viewer.graphics_session.requested.label()));
    }
    ui.add_space(5.);
    if ui
        .button(tr("Копировать информацию о системе", "Copy system info"))
        .clicked()
    {
        ui.ctx()
            .copy_text(system_info(viewer.engine_version, viewer.graphics_active));
    }
    ui.collapsing(tr("Лицензии", "Licenses"), |ui| {
        ui.strong("GPL-3.0-only");
        ui.label(tr(
            "Уведомления о сторонних компонентах включены в дистрибутив.",
            "Third-party notices are included in the distribution.",
        ));
        ScrollArea::vertical()
            .id_salt("license-body")
            .max_height(240.)
            .show(ui, |ui| {
                ui.monospace(GPL);
                ui.monospace(NOTICES);
            });
    });
    ui.separator();
    ui.colored_label(
        palette.text_secondary,
        "Powered by Rust · wgpu · egui · WGSL",
    );
    ui.label("GPL-3.0-only");
    ui.label("© 2026 Nick Rashevsky");
    ui.add_space(4.);
    ui.colored_label(palette.warning, warning());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn about_localization_and_diagnostics_are_closed_to_external_strings() {
        let old = Language::current();
        for (lang, phrase, word) in [
            (
                Language::Russian,
                "Создан врачом. Для врачей.",
                "Экспериментальная",
            ),
            (
                Language::English,
                "Built by a physician. For physicians.",
                "Experimental",
            ),
        ] {
            lang.activate();
            assert_eq!(window_title(), format!("Voxel {VERSION}"));
            assert_eq!(headline(), phrase);
            assert!(warning().contains(word));
            let info = system_info(EngineVersion::Re2, "private-host /tmp/record.dcm");
            assert!(
                info.contains("Advanced") && !info.contains("private") && !info.contains(".dcm")
            );
            assert!(
                GITHUB.is_some() && BOOSTY.starts_with("https:") && DONATIONS.starts_with("https:")
            );
            assert!(GPL.contains("Version 3, 29 June 2007"));
        }
        old.activate();
    }
}
