mod about;
use super::*;
use crate::volume_engine::{
    quality::{Interpolation, Preset as QualityPreset, Upscale},
    re2::{GradientMethod, LightingMode, ess::EssMode},
    resolution::Resolution,
    settings::SettingsGeometry,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    General,
    Language,
    Appearance,
    Rendering,
    Performance,
    Pacs,
    Storage,
    Diagnostics,
    About,
}

impl Section {
    const ALL: [Self; 9] = [
        Self::General,
        Self::Language,
        Self::Appearance,
        Self::Rendering,
        Self::Performance,
        Self::Pacs,
        Self::Storage,
        Self::Diagnostics,
        Self::About,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::General => tr("Основные", "General"),
            Self::Language => tr("Язык", "Language"),
            Self::Appearance => tr("Внешний вид", "Appearance"),
            Self::Rendering => tr("3D-визуализация", "3D Visualization"),
            Self::Performance => tr("Производительность", "Performance"),
            Self::Pacs => "PACS",
            Self::Storage => tr("Хранилище", "Storage"),
            Self::Diagnostics => tr("Диагностика", "Diagnostics"),
            Self::About => tr("О программе", "About"),
        }
    }
}

pub(super) struct LayoutState {
    geometry: SettingsGeometry,
    page: Section,
    live_geometry: Option<SettingsGeometry>,
    moved: bool,
}

impl LayoutState {
    pub(super) fn load() -> Self {
        Self {
            geometry: SettingsGeometry::load(),
            page: Section::General,
            live_geometry: None,
            moved: false,
        }
    }
}

impl Viewer {
    pub(super) fn settings_modal(&mut self, ctx: &Context) {
        if !self.settings_open || self.picker.is_some() {
            return;
        }

        let colors = theme::chrome(ctx);
        let mut open = true;
        let mut open_other = false;
        let mut page = self.settings_layout.page;
        let advanced = std::env::var("VOXEL_DEVELOPER").as_deref() == Ok("1");
        if !advanced && matches!(page, Section::Performance | Section::Diagnostics) { page = Section::Rendering; }
        let mut language = self.language;
        let mut touch = self.touch.settings;
        let mut engine_version = self.engine_version;
        let mut api = self.graphics_preference;
        let mut quality = self.render_quality;
        let mut disk = self.residency.settings.clone();
        let mut clear_disk = false;
        let mut restore = false;
        let mut retry = false;
        let geometry = self.settings_layout.geometry;
        let bounds = ctx.content_rect().shrink(8.0);
        let max_size = (bounds.size() - vec2(34.0, 62.0)).max(vec2(190.0, 145.0));
        let size = geometry
            .size
            .map_or(vec2(1100., 700.), |v| vec2(v[0], v[1]))
            .min(max_size);
        let position = geometry
            .origin
            .map_or(bounds.center() - (size + vec2(22., 37.)) * 0.5, |p| {
                pos2(p[0], p[1])
            });
        let mut body_size = None;

        let result = egui::Window::new(tr("Настройки", "Settings"))
            .id(Id::new("desktop-settings"))
            .open(&mut open)
            .frame(modal_frame(ctx))
            .collapsible(false)
            .resizable(true)
            .default_size(size)
            .max_size(max_size)
            .min_size(vec2(390.0, 245.0).min(max_size))
            .default_pos(position)
            .constrain_to(bounds)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                let compact = ui.available_width() < 575.0;
                if compact {
                    ComboBox::from_id_salt("settings-category").selected_text(page.label()).show_ui(ui, |ui| {
                        for section in Section::ALL {
                            if !advanced && matches!(section, Section::Performance | Section::Diagnostics) { continue; }
                            ui.selectable_value(&mut page, section, section.label());
                        }
                    });
                    ui.separator();
                }
                ui.horizontal_top(|ui| {
                    if !compact {
                        let rail = vec2(186.0, ui.available_height());
                        ui.allocate_ui_with_layout(rail, egui::Layout::top_down(Align::Min), |ui| {
                            ScrollArea::vertical().id_salt("settings-navigation").show(ui, |ui| {
                                for section in Section::ALL {
                            if !advanced && matches!(section, Section::Performance | Section::Diagnostics) { continue; }
                                    let label = Button::new(section.label()).selected(page == section);
                                    if ui.add_sized([ui.available_width(), 31.0], label).clicked() {
                                        page = section;
                                    }
                                }
                            });
                        });
                        ui.separator();
                    }
                    ui.vertical(|ui| {
                        let panel_width = ui.available_width();
                        ScrollArea::vertical()
                            .id_salt(("settings-section", page as u8))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_max_width(panel_width);
                                ui.heading(page.label());
                                ui.add_space(3.0);
                                match page {
                                    Section::General => {
                                        ui.checkbox(&mut touch.enabled, tr("Сенсорные жесты", "Touch gestures"));
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(tr("Размер элементов", "Control size"));
                                            for (mode, label) in [
                                                (touch::UiMode::Auto, tr("Авто", "Auto")),
                                                (touch::UiMode::Large, tr("Сенсорный", "Touch")),
                                                (touch::UiMode::Compact, tr("Компактный", "Compact")),
                                            ] {
                                                ui.selectable_value(&mut touch.ui, mode, label);
                                            }
                                        });
                                        ui.checkbox(&mut touch.keyboard, tr("Экранная клавиатура", "On-screen keyboard"));
                                    }
                                    Section::Language => {
                                        ui.selectable_value(&mut language, Language::Russian, "Русский");
                                        ui.selectable_value(&mut language, Language::English, "English");
                                    }
                                    Section::Appearance => self.appearance_ui(ui),
                                    Section::Rendering => {
                                        let configurable = self.startup == Startup::Normal;
                                        ui.add_enabled_ui(configurable, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                                ui.label(tr("Движок 3D", "3D rendering engine"));
                                                ComboBox::from_id_salt("standard-engine-version").selected_text(engine_version.label()).show_ui(ui, |ui| {
                                                    for version in [EngineVersion::Re1, EngineVersion::Re2] {
                                                        ui.selectable_value(&mut engine_version, version, version.label());
                                                    }
                                                });
                                            });
                                        });
                                        let (status, failure) = self.engine_version_status();
                                        ui.colored_label(colors.text_secondary, status);
                                        if let Some(failure) = failure {
                                            ui.small(engine_failure(failure));
                                            retry = ui.button(tr("Повторить Advanced", "Retry Advanced")).clicked();
                                        }
                                        ui.separator();
                                        basic_presets(ui, &mut quality);
                                        if advanced {
                                            ui.separator();
                                            advanced_settings(ui, &mut quality, self.quality, self.smoothing);
                                        }
                                    }
                                    Section::Performance => {
                                        ui.add_enabled_ui(self.startup == Startup::Normal, |ui| {
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(tr("Графический API", "Graphics API"));
                                                ComboBox::from_id_salt("graphics-api").selected_text(api.label()).show_ui(ui, |ui| {
                                                    for value in std::iter::once(Api::Auto).chain(Api::compiled().iter().copied()) {
                                                        ui.selectable_value(&mut api, value, value.label());
                                                    }
                                                });
                                            });
                                        });
                                        ui.small(format!("{} {} · {} {}", tr("Запрошен", "Requested"),
                                            self.graphics_session.requested.label(), tr("Активен", "Active"), self.graphics_active));
                                        if api != self.graphics_session.saved {
                                            ui.small(tr("Изменение графического API вступит в силу после перезапуска.",
                                                "The graphics API change takes effect after restart."));
                                        }
                                        if self.graphics_session.fallback.is_some() {
                                            ui.colored_label(colors.error, tr("Активен резервный графический API.",
                                                "A fallback graphics API is active."));
                                        }
                                        ui.separator();
                                        ui.horizontal_wrapped(|ui| {
                                            ui.checkbox(&mut quality.boost, "Voxel Dynamic Boost");
                                            if quality.boost {
                                                ui.add(DragValue::new(&mut quality.boost_fps).range(15..=60).suffix(" FPS"));
                                            }
                                        });
                                        ui.horizontal_wrapped(|ui| {
                                            ui.checkbox(&mut quality.adaptive, tr("Адаптация качества (VAQC)", "Adaptive quality (VAQC)"));
                                            if quality.adaptive {
                                                ComboBox::from_id_salt("adaptive-target-fps").selected_text(format!("{} FPS", quality.adaptive_fps)).show_ui(ui, |ui| {
                                                    for fps in [15, 20, 30] {
                                                        ui.selectable_value(&mut quality.adaptive_fps, fps, format!("{fps} FPS"));
                                                    }
                                                });
                                            }
                                        });
                                        ui.add_enabled_ui(quality.adaptive, |ui| {
                                            ui.checkbox(&mut quality.performance_volume,
                                                tr("Разрешить уменьшение GPU-тома ради скорости", "Allow GPU volume reduction for performance"));
                                        });
                                        restore = ui.button(tr("Восстановить адаптивное качество", "Restore adaptive quality")).clicked();
                                    }
                                    Section::Pacs => {
                                        if ui.button(tr("Открыть PACS и подключения", "Open PACS and connections")).clicked() {
                                            self.catalog.open = true;
                                            self.browser_source = BrowserSource::Pacs;
                                            if self.pacs.servers.is_empty() && self.pacs.editor.is_none() && self.pacs.error.is_empty() {
                                                self.pacs.edit(None);
                                            }
                                            open_other = true;
                                        }
                                    }
                                    Section::Storage => {
                                        if ui.button(tr("Открыть Voxel Vault", "Open Voxel Vault")).clicked() {
                                            self.vault.open = true;
                                            open_other = true;
                                        }
                                        ui.separator();
                                        ui.label(tr("Дисковый кэш Voxel", "Voxel disk cache"));
                                        ui.checkbox(&mut disk.enabled, tr("Использовать дисковый кэш", "Use disk cache"));
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(tr("Максимальный размер", "Maximum size"));
                                            ui.add(DragValue::new(&mut disk.max_gib).range(1..=64).suffix(" GiB"));
                                        });
                                        let persisted = disk.directory.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned());
                                        let id = Id::new("settings-disk-cache-path");
                                        let mut directory = ctx.data_mut(|data| data.get_temp::<String>(id)).unwrap_or(persisted);
                                        ui.horizontal_wrapped(|ui| {
                                            ui.add(TextEdit::singleline(&mut directory).hint_text(tr("Системный каталог кэша", "Default cache location")));
                                            if ui.button(tr("Применить путь", "Apply path")).clicked() {
                                                disk.directory = (!directory.trim().is_empty()).then(|| PathBuf::from(directory.trim()));
                                            }
                                        });
                                        ctx.data_mut(|data| data.insert_temp(id, directory));
                                        let mib = self.residency.disk_report()["usage"]["stored_bytes"].as_u64().unwrap_or_default() / (1024*1024);
                                        ui.small(localized_format!("Занято · {mib} МиБ", "Stored · {mib} MiB"));
                                        clear_disk = ui.button(tr("Очистить кэш", "Clear cache")).clicked();
                                    }
                                    Section::Diagnostics => {
                                        if let Some(path) = app_log::path() {
                                            ui.small(tr("Журнал программы", "Application log")).on_hover_text(path.display().to_string());
                                            ui.monospace("voxel.log");
                                        }
                                        let adapter = match &self.gpu {
                                            Some(VolumeRenderer::Wgpu { state, .. }) => Some(state),
                                            _ => None,
                                        };
                                        volume_wgpu::Renderer::render_inspector(ui, adapter, self.volume.as_ref().map(|v| v.size),
                                            engine_version.label(), self.engine_version_status().0,
                                            self.graphics_session.diagnostics(self.graphics_preference, self.graphics_active),
                                            self.residency.report(self.volume.as_deref()));
                                    }
                                    Section::About => about::show(ui, self),
                                }
                                if !self.settings_error.is_empty() {
                                    ui.colored_label(colors.error, &self.settings_error);
                                }
                            });
                    });
                });
                body_size = Some(ui.min_size());
            });
        self.settings_open = open && !open_other && !ctx.input(|i| i.key_pressed(Key::Escape));
        self.settings_layout.page = page;
        if let Some((rect, size)) = result.map(|r| r.response.rect).zip(body_size) {
            let next = SettingsGeometry {
                origin: Some([rect.left().round(), rect.top().round()]),
                size: Some([size.x.round(), size.y.round()]),
            };
            let dragging = ctx.input(|i| i.pointer.any_down());
            if dragging
                && self
                    .settings_layout
                    .live_geometry
                    .is_some_and(|last| last != next)
            {
                self.settings_layout.moved = true;
            }
            if !dragging
                && std::mem::take(&mut self.settings_layout.moved)
                && next != geometry
                && next.save().is_ok()
            {
                self.settings_layout.geometry = next;
            }
            self.settings_layout.live_geometry = Some(next);
        }
        let save_error = |error| {
            localized_format!(
                "Не удалось сохранить настройки · {error}",
                "Could not save settings · {error}"
            )
        };
        if touch != self.touch.settings {
            self.touch.settings = touch;
            self.settings_error = touch.save().err().map_or_else(String::new, &save_error);
        }
        if language != self.language {
            self.language = language;
            language.activate();
            self.settings_error = language
                .save()
                .err()
                .map_or_else(String::new, |error| save_error(error.into()));
            ctx.send_viewport_cmd(ViewportCommand::Title(window_title()));
            if !self.loading && !self.status_error && self.series().is_some() {
                self.status = self.series_status();
            }
        }
        if engine_version != self.engine_version {
            self.set_engine_version(engine_version, EngineVersion::save);
        }
        if self.startup == Startup::Normal && api != self.graphics_preference {
            match api.save() {
                Ok(()) => {
                    self.graphics_preference = api;
                    self.settings_error.clear();
                }
                Err(error) => self.settings_error = save_error(error),
            }
        }
        if clear_disk {
            self.residency.clear_disk();
        }
        if self.startup == Startup::Normal && disk != self.residency.settings {
            match disk.save() {
                Ok(()) => {
                    self.residency.clear_disk();
                    disk.cleanup_abandoned();
                    self.residency.settings = disk;
                    self.settings_error.clear();
                }
                Err(error) => self.settings_error = save_error(error),
            }
        }
        if quality != self.render_quality {
            match quality.save() {
                Ok(()) => {
                    self.render_quality = quality;
                    if let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu {
                        volume_wgpu::Renderer::set_render_quality(state, quality);
                    }
                    self.settings_error.clear();
                    self.volume_motion = Some(Instant::now());
                    ctx.request_repaint_after(Duration::from_millis(160));
                }
                Err(error) => self.settings_error = save_error(error),
            }
        }
        if restore && let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu {
            volume_wgpu::Renderer::restore_render_quality(state);
        }
        if retry {
            self.retry_experimental();
        }
    }
}

fn preset_label(preset: QualityPreset) -> &'static str {
    match preset {
        QualityPreset::Auto => tr("Авто", "Auto"),
        QualityPreset::Fast => tr("Производительность", "Performance"),
        QualityPreset::Balanced => tr("Сбалансированный", "Balanced"),
        QualityPreset::High => tr("Высокий", "High"),
        QualityPreset::Ultra => tr("Ультра", "Ultra"),
        QualityPreset::Custom => tr("Ручной", "Custom"),
    }
}

fn basic_presets(ui: &mut Ui, quality: &mut RenderQuality) {
    for (preset, explanation) in [
        (QualityPreset::Auto, tr("По возможностям видеокарты", "Match GPU capabilities")),
        (
            QualityPreset::Fast,
            tr(
                "Быстрый отклик на слабых GPU",
                "Responsive on low-power GPUs",
            ),
        ),
        (
            QualityPreset::Balanced,
            tr("Повседневная реконструкция", "Everyday reconstruction"),
        ),
        (
            QualityPreset::High,
            tr("Более плотная выборка луча", "Denser ray sampling"),
        ),
        (
            QualityPreset::Ultra,
            tr("Детальное статическое изображение", "Detailed static image"),
        ),
    ] {
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(quality.preset == preset, preset_label(preset))
                .clicked()
            {
                quality.select_preset(preset);
            }
            ui.small(explanation);
        });
    }
}

fn advanced_settings(ui: &mut Ui, quality: &mut RenderQuality, legacy: Quality, smoothing: f32) {
    ui.small(format!(
        "{} · {}",
        tr("Профиль", "Profile"),
        preset_label(quality.preset)
    ));
    let mut detail = quality.options(legacy);
    let initial_detail = detail;
    let before = *quality;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Разрешение прохода Advanced", "Advanced pass resolution"));
        ComboBox::from_id_salt("re2-render-resolution")
            .selected_text(quality.resolution.label())
            .show_ui(ui, |ui| {
                for size in Resolution::OPTIONS {
                    ui.selectable_value(&mut quality.resolution, size, size.label());
                }
            });
        if ui.small_button(tr("Сброс", "Reset")).clicked() {
            quality.resolution = Resolution::default();
        }
    });
    ui.small(tr(
        "Более высокое разрешение увеличивает число лучей.",
        "Higher resolution casts more rays.",
    ));
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Подробность прохода", "Pass detail"));
        for profile in [Profile::Auto, Profile::Basic, Profile::Advanced] {
            ui.selectable_value(&mut detail.profile, profile, profile.label());
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.add(
            Slider::new(&mut detail.step, 0.5..=2.5)
                .step_by(0.05)
                .text(tr("Множитель шага луча", "Ray step multiplier")),
        );
        if ui.small_button(tr("Сброс", "Reset")).clicked() {
            detail.step = 1.0;
        }
    });
    ui.small(tr(
        "Больший шаг уменьшает число проб. Минимальный физический шаг виден в диагностике.",
        "Larger steps use fewer samples. Inspect the physical step limit in Diagnostics.",
    ));
    let mut amount = detail.smoothing.unwrap_or(smoothing);
    ui.horizontal_wrapped(|ui| {
        if ui
            .add(
                Slider::new(&mut amount, 0.0..=1.0)
                    .text(tr("Сглаживание нормалей", "Normal smoothing")),
            )
            .changed()
        {
            detail.smoothing = Some(amount);
        }
        if ui.small_button(tr("Сброс", "Reset")).clicked() {
            detail.smoothing = None;
        }
    });
    ui.small(tr(
        "Влияет на освещение поверхности. Плотность и прозрачность не меняются.",
        "Affects surface lighting only. Density and opacity are unchanged.",
    ));
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Фильтрация Advanced", "Advanced filtering"));
        for (value, label) in [
            (Interpolation::Automatic, tr("Авто", "Auto")),
            (Interpolation::Hardware, tr("Трилинейная", "Trilinear")),
            (Interpolation::Bilinear, tr("Билинейная XY", "Bilinear XY")),
            (Interpolation::Manual, tr("Ручная", "Manual")),
            (Interpolation::Nearest, tr("Ближайшая", "Nearest")),
        ] {
            ui.selectable_value(&mut detail.interpolation, value, label);
        }
    });
    ui.small(tr(
        "Если GPU-фильтрация недоступна, используется ручная трилинейная интерполяция.",
        "Manual trilinear interpolation is used when GPU filtering is unavailable.",
    ));
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Градиенты Advanced", "Advanced gradients"));
        for (value, label) in [
            (GradientMethod::Central, tr("Центральные", "Central")),
            (GradientMethod::OneSided, tr("Односторонние", "One-sided")),
            (
                GradientMethod::LegacyExtinction,
                tr("Исторический", "Legacy extinction"),
            ),
        ] {
            ui.selectable_value(&mut detail.gradient, value, label);
        }
    });
    ui.small(tr(
        "Центральные разности симметричны. Односторонние требуют меньше проб.",
        "Central differences are symmetric. One-sided differences require fewer samples.",
    ));
    ui.collapsing(tr("Оптимизация объёма", "Volume optimization"), |ui| {
        use crate::volume_engine::lod::{Mode, Pool};
        let lod = &mut quality.lod;
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Разрешение DVR по Z", "DVR resolution along Z"));
            let options = [
                (Mode::Native, tr("Исходное", "Native")),
                (Mode::Median1, "1×"),
                (Mode::Median2, "2×"),
                (Mode::Median3, "3×"),
                (Mode::Custom, tr("Вручную", "Custom")),
            ];
            let selected = options.iter().find(|(mode, _)| *mode == lod.mode).unwrap().1;
            ComboBox::from_id_salt("re2-volume-lod").selected_text(selected).show_ui(ui, |ui| {
                for (mode, label) in options {
                    ui.selectable_value(&mut lod.mode, mode, label);
                }
            });
            if lod.mode == Mode::Custom {
                ui.add(DragValue::new(&mut lod.custom_mm).range(0.05..=30.0)
                    .speed(0.01).suffix(tr(" мм", " mm")));
            }
        });
        if lod.mode != Mode::Native {
            ui.horizontal_wrapped(|ui| {
                ui.label(tr("Агрегация по Z", "Z pooling"));
                for pool in [Pool::Average, Pool::Maximum, Pool::Minimum, Pool::Hybrid] {
                    ui.selectable_value(&mut lod.pool, pool, pool.label());
                }
            });
            if lod.pool == Pool::Hybrid {
                ui.add(Slider::new(&mut lod.hybrid, 0..=100)
                    .text(tr("Вес максимума, %", "Maximum weight, %")));
            }
            ui.small(tr(
                "Только DVR. Агрегация может сместить границы. Для новых измерений в 3D выберите исходное разрешение.",
                "DVR only. Pooling can shift boundaries. Select Native for new 3D measurements.",
            ));
        }
        ui.checkbox(&mut lod.jitter, tr("Стабильный сдвиг проб", "Stable ray jitter"));
        if ui.small_button(tr("Сбросить оптимизацию объёма", "Reset volume optimization")).clicked() {
            *lod = Default::default();
        }
    });
    let old_light_mode = detail.light.mode;
    ui.collapsing(
        tr("Освещение и материал", "Lighting and material"),
        |ui| {
            ui.horizontal_wrapped(|ui| {
                for (mode, label) in [
                    (LightingMode::Profile, tr("По профилю", "By profile")),
                    (LightingMode::Unlit, tr("Выкл.", "Off")),
                    (LightingMode::Ambient, tr("Фоновое", "Ambient")),
                    (LightingMode::Diffuse, tr("Рассеянное", "Diffuse")),
                    (LightingMode::Relief, tr("Рельеф", "Relief")),
                    (
                        LightingMode::Local,
                        tr("Рассеянное и бликовое", "Diffuse + specular"),
                    ),
                ] {
                    ui.selectable_value(&mut detail.light.mode, mode, label);
                }
            });
            if detail.light.mode == LightingMode::Relief && detail.light.mode != old_light_mode {
                detail.light.coefficients = crate::volume_engine::re2::Lighting::RELIEF;
            }
            ui.small(tr(
                "Один направленный источник, слабый фон и мягкие блики.",
                "One directional light, a weak ambient term and subtle highlights.",
            ));
            ui.checkbox(
                &mut detail.light.fixed_direction,
                tr(
                    "Фиксировать направление в координатах пациента",
                    "Fix direction in patient space",
                ),
            );
            for (i, label) in [
                tr("Фон", "Ambient"),
                tr("Рассеянный свет", "Diffuse"),
                tr("Отражение", "Specular"),
                tr("Резкость блика", "Shininess"),
            ]
            .iter()
            .enumerate()
            {
                let range = if i == 3 { 1.0..=128.0 } else { 0.0..=1.0 };
                ui.add(Slider::new(&mut detail.light.coefficients[i], range).text(*label));
            }
            if ui
                .small_button(tr("Сбросить свет", "Reset lighting"))
                .clicked()
            {
                detail.light = Default::default();
            }
        },
    );
    ui.horizontal_wrapped(|ui| {
        ui.label(tr("Пропуск пустых областей", "Empty space skipping"));
        for mode in EssMode::OPTIONS {
            ui.selectable_value(&mut quality.ess, mode, mode.label());
        }
    });
    ui.collapsing(tr("Обработка изображения", "Image reconstruction"), |ui| {
        ui.checkbox(&mut quality.post.fxaa, "FXAA");
        ui.small(tr("Смягчает ступенчатые контуры готового DVR-кадра.",
            "Softens jagged edges in the resolved DVR frame."));
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Масштабирование", "Upscaling"));
            ComboBox::from_id_salt("dvr-upscale").selected_text(quality.post.upscale.label()).show_ui(ui, |ui| {
                for mode in Upscale::OPTIONS {
                    ui.selectable_value(&mut quality.post.upscale, mode, mode.label());
                }
            });
        });
        ui.checkbox(&mut quality.post.native_when_idle,
            tr("Восстановить нативное разрешение после движения", "Restore native resolution after motion"));
        ui.small(tr("FSR 1 уменьшает разрешение DVR-прохода. При FSR фильтр FXAA применяется только в нативном режиме.",
            "FSR 1 reduces the DVR pass size. FXAA applies when reconstruction is native."));
        if ui.small_button(tr("Сбросить обработку", "Reset image reconstruction")).clicked() {
            quality.post = Default::default();
        }
    });
    if detail != initial_detail {
        quality.detail = Some(detail.sanitized());
    }
    if before != *quality {
        quality.preset = QualityPreset::Custom;
    }
    if ui
        .button(tr("Сбросить профиль качества", "Reset quality profile"))
        .clicked()
    {
        let preset = if quality.preset == QualityPreset::Custom {
            QualityPreset::Balanced
        } else {
            quality.preset
        };
        quality.select_preset(preset);
    }
}
