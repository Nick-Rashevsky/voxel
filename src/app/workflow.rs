use super::*;

// Draw the keys explicitly because not all UI fonts include U+2328.
pub(super) fn keyboard_button(ui: &mut Ui) -> Response {
    let response = ui.add_sized(vec2(31., 24.), Button::new(""));
    let center = response.rect.center();
    let painter = ui.painter();
    let ink = ui.visuals().text_color();
    painter.rect_stroke(
        Rect::from_center_size(center, vec2(21., 14.)),
        2.,
        Stroke::new(1., ink),
        StrokeKind::Inside,
    );
    for row in [-3.5, 0.] {
        for column in -2..=2 {
            painter.circle_filled(center + vec2(column as f32 * 3.5, row), 0.9, ink);
        }
    }
    painter.line_segment(
        [center + vec2(-5., 3.5), center + vec2(5., 3.5)],
        Stroke::new(1.5, ink),
    );
    response
}

impl Viewer {
    pub(super) fn forget_recent(&mut self, uid: &str) {
        if self.loading || self.pacs.busy || self.vault.busy() || self.export.is_some() {
            return;
        }
        let recent = &mut self.recent;
        recent.studies.retain(|s| s.series.study != uid);
        recent.batch_studies.remove(uid);
        recent.decoded.retain(|(s, _)| s.key.study != uid);
        recent.slices.retain(|k, _| k.study != uid);
        recent.reconstructions.retain(|k, _| k.study != uid);
        self.partial_series.retain(|key| key.study != uid);
        self.cached_catalog.forget_cached(uid);
        self.pacs.cache.retain(|(_, study, _), _| study != uid);
        self.series_drag = None;
        // Only release owned cache references. Open panes retain their pixel owners.
        #[cfg(not(target_os = "android"))]
        self.residency.forget_study(uid);
    }

    pub(super) fn resume_layout(&mut self, ctx: &Context, layout: Layout) {
        self.request_layout(ctx, layout);
        if self.requested_layout == Some(layout) {
            self.layout = layout;
        }
    }

    pub(super) fn drop_reconstruction(&mut self, ctx: &Context, key: SeriesKey) {
        if self.partial_series.contains(&key)
            || self.loaded_series(&key).is_some_and(|s| s.incomplete)
        {
            self.status = tr(
                "Неполная серия PACS · реконструкция недоступна",
                "Incomplete PACS series · reconstruction unavailable",
            )
            .into();
            self.status_error = true;
            return;
        }
        let layout = self.layout;
        let source = self.series_source(&key);
        if let Some(series) = self.loaded_series(&key) {
            self.present_primary(ctx, series, matches!(source, Some(Source::Cache(_))), false);
            self.resume_layout(ctx, layout);
        } else if let Some(source) = source {
            self.load(
                ctx,
                source,
                Some(key),
                LoadDialog::Reconstruct(layout),
                tr("Открываем серию…", "Opening series…"),
            );
        }
    }

    pub(super) fn clear_recent(&mut self) {
        let ids: BTreeSet<_> = self.recent.studies.iter().map(|s| s.series.study.clone())
            .chain(self.pacs.cache.keys().map(|(_,uid,_)|uid.clone())).collect();
        for uid in ids { self.forget_recent(&uid); }
    }

    pub(super) fn workflow_windows(&mut self, ctx: &Context) {
        if self.confirm_clear {
            let dialog = Modal::new(Id::new("clear_recent")).show(ctx,|ui|{
                ui.label(tr("Очистить недавние исследования и временный кэш? Открытые снимки останутся в памяти.","Clear recent studies and temporary cache? Open images will remain in memory."));
                ui.horizontal(|ui|{
                    if ui.button(tr("Отмена","Cancel")).clicked() { self.confirm_clear=false; }
                    if ui.button(tr("Очистить","Clear")).clicked() {
                        self.confirm_clear=false;
                        self.clear_recent();
                    }
                });
            });
            if dialog.should_close() {
                self.confirm_clear = false;
            }
        }
        egui::Window::new(tr("Горячие клавиши", "Shortcuts"))
            .open(&mut self.shortcuts_open)
            .vscroll(true)
            .show(ctx, |ui| {
                let binding = |k: &KeyboardShortcut| ctx.format_shortcut(k);
                let row = |ui: &mut Ui, key: &str, text: &str| {
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::symmetric(5, 1))
                        .fill(ui.visuals().extreme_bg_color)
                        .show(ui, |ui| {
                            ui.monospace(key);
                        });
                    ui.label(text);
                    ui.end_row();
                };
                let group = |ui: &mut Ui, name: &str| {
                    ui.strong(name);
                    ui.label("");
                    ui.end_row();
                };
                egui::Grid::new("shortcut-table")
                    .striped(true)
                    .spacing([12., 2.])
                    .show(ui, |ui| {
                        group(ui, tr("Общие команды", "General"));
                        row(ui, &binding(&OPEN_KEY), tr("Открыть DICOM", "Open DICOM"));
                        row(
                            ui,
                            &binding(&ESCAPE_KEY),
                            tr(
                                "Отмена / выход из увеличенного окна",
                                "Cancel / leave maximized pane",
                            ),
                        );
                        group(ui, tr("Навигация", "Navigation"));
                        for button in mouse::BUTTONS {
                            row(ui, mouse::label(button), self.mouse.get(button).label());
                        }
                        let wheel = tr("Колесо", "Wheel");
                        let right = tr("ПКМ", "Right click");
                        row(ui, wheel, tr("Листать срезы", "Scroll slices"));
                        row(
                            ui,
                            tr("Ctrl + колесо", "Ctrl + wheel"),
                            tr("Масштаб", "Zoom"),
                        );
                        row(
                            ui,
                            right,
                            tr(
                                "На инструменте — назначить кнопку",
                                "On tool — assign mouse button",
                            ),
                        );
                        for measurements in [false, true] {
                            if measurements {
                                group(ui, tr("Измерения", "Measurements"));
                            }
                            for (tool, _, _, key) in TOOL_KEYS {
                                if matches!(
                                    tool,
                                    Tool::Length
                                        | Tool::Angle
                                        | Tool::Cobb
                                        | Tool::Ellipse
                                        | Tool::Outline
                                        | Tool::Hu
                                ) == measurements
                                {
                                    row(ui, key, tool.label());
                                }
                            }
                        }
                        row(ui, "I", tr("Инверсия монохромного изображения", "Invert monochrome image"));
                        row(ui, &binding(&UNDO_KEY), tr("Отменить", "Undo"));
                        row(
                            ui,
                            &binding(&DELETE_KEY),
                            tr("Удалить выбранное", "Remove selected"),
                        );
                        row(
                            ui,
                            right,
                            tr(
                                "У линии или угла — сквозное измерение",
                                "Near line or angle — Caliper",
                            ),
                        );
                        group(ui, "2D");
                        row(ui, &binding(&LINK_KEY), tr("Связать окна", "Link panes"));
                        row(
                            ui,
                            tr("Двойной щелчок", "Double click"),
                            tr("Развернуть окно", "Maximize pane"),
                        );
                        group(ui, "MPR");
                        row(
                            ui,
                            wheel,
                            tr("Срезы активной плоскости", "Scroll active plane"),
                        );
                        group(ui, "2D / MPR");
                        for (i, (name, _)) in
                            window_presets(Window::linear(0., 1.)).iter().enumerate()
                        {
                            row(ui, PRESET_KEYS[i].name(), name);
                        }
                        group(ui, "3D");
                        row(ui, wheel, tr("Масштаб", "Zoom"));
                        row(
                            ui,
                            tr("Перетаскивание", "Drag"),
                            tr("Вращение инструментом прокрутки", "Orbit with scroll tool"),
                        );
                        for (key, p) in PRESET_KEYS.into_iter().zip(Preset::ALL) {
                            row(ui, key.name(), clinical_preset(p).label());
                        }
                    });
            });
    }
}
