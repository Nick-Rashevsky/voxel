use super::*;
use crate::theme::{self, Color, Error, Import, Manager, Replacement, Source as ThemeSource};

pub(super) struct AppearancePanel {
    manager: Manager,
    preview: Option<String>,
    replace: Option<Replacement>,
    delete: Option<String>,
    accent_input: Option<String>,
    notice: Option<(&'static str, &'static str)>,
    error: Option<Error>,
    #[cfg(target_os = "android")]
    pending: bool,
}

enum Document {
    Import,
    Export,
}

impl AppearancePanel {
    pub fn load(ctx: &Context) -> Self {
        let panel = Self {
            manager: Manager::load(),
            preview: None,
            replace: None,
            delete: None,
            accent_input: None,
            notice: None,
            error: None,
            #[cfg(target_os = "android")]
            pending: false,
        };
        panel.apply(ctx, false);
        panel
    }

    pub fn apply(&self, ctx: &Context, touch: bool) {
        theme::apply(
            ctx,
            self.manager.effective(),
            self.manager.active().theme.metadata.dark,
            touch,
        );
    }

    fn import(&mut self, result: Result<Vec<u8>, Error>) {
        self.notice = None;
        self.error = None;
        match result.and_then(|bytes| self.manager.begin_import(bytes)) {
            Ok(Import::Installed(id)) => self.imported(id),
            Ok(Import::Confirm(replace)) => self.replace = Some(replace),
            Err(error) => self.error = Some(error),
        }
    }

    fn imported(&mut self, id: String) {
        let already_active = self.manager.preferences.theme_id == id;
        self.preview = Some(id);
        self.notice = Some(if already_active {
            ("Активная тема обновлена.", "Active theme updated.")
        } else {
            (
                "Тема импортирована. Нажмите «Применить тему», чтобы включить её.",
                "Theme imported. Select Apply theme to activate it.",
            )
        });
    }

    fn ui(&mut self, ui: &mut Ui) -> Option<Document> {
        let mut document = None;
        let old = self.manager.preferences.clone();
        let mut commit = false;
        let mut preview = self
            .preview
            .take()
            .filter(|id| self.manager.entry(id).is_some());
        let selected = preview
            .as_deref()
            .unwrap_or(&self.manager.preferences.theme_id);
        let mut selected_id = selected.to_owned();
        let active = self.manager.active().theme.metadata.name.as_str();
        let selected_name = self
            .manager
            .entry(selected)
            .map_or(active, |entry| &entry.theme.metadata.name);
        ComboBox::from_id_salt("appearance-theme")
            .selected_text(selected_name)
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for &group in theme::GROUPS {
                    ui.strong(group);
                    for entry in self.manager.entries() {
                        if matches!(entry.source, ThemeSource::BuiltIn(name) if name == group) {
                            ui.selectable_value(
                                &mut selected_id,
                                entry.theme.metadata.id.clone(),
                                &entry.theme.metadata.name,
                            );
                        }
                    }
                }
                if self
                    .manager
                    .entries()
                    .any(|entry| !matches!(entry.source, ThemeSource::BuiltIn(_)))
                {
                    ui.separator();
                    ui.strong(tr("Пользовательские темы", "Custom themes"));
                    for entry in self.manager.entries() {
                        if !matches!(entry.source, ThemeSource::BuiltIn(_)) {
                            ui.selectable_value(
                                &mut selected_id,
                                entry.theme.metadata.id.clone(),
                                &entry.theme.metadata.name,
                            );
                        }
                    }
                }
            });
        if selected_id != selected {
            preview = Some(selected_id.clone());
            self.notice = None;
        }
        let entry = self
            .manager
            .entry(&selected_id)
            .unwrap_or_else(|| self.manager.active());
        let info = &entry.theme.metadata;
        let can_export = !matches!(entry.source, ThemeSource::BuiltIn(_));
        let can_delete = matches!(entry.source, ThemeSource::User(_));
        ui.label(RichText::new(info.name.as_str()).strong());
        ui.small(match entry.source {
            ThemeSource::BuiltIn(_) => tr("Встроенная тема", "Built-in theme"),
            ThemeSource::Portable => tr("Тема рядом с программой", "Theme beside the app"),
            ThemeSource::User(_) => tr("Пользовательская тема", "Custom theme"),
        });
        if let Some(author) = &info.author {
            ui.small(format!("{} · {author}", tr("Автор", "Author")));
        }
        if let Some(description) = &info.description {
            ui.label(description);
        }
        let colors = if selected_id == self.manager.preferences.theme_id {
            self.manager.effective()
        } else {
            entry.theme.palette()
        };
        preview_palette(ui, colors);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    selected_id != self.manager.preferences.theme_id,
                    Button::new(tr("Применить тему", "Apply theme")),
                )
                .clicked()
            {
                self.manager.preferences.theme_id.clone_from(&selected_id);
                preview = None;
                self.notice = None;
            }
            if can_export
                && ui
                    .button(tr("Экспортировать TOML", "Export TOML"))
                    .clicked()
            {
                document = Some(Document::Export);
            }
            if can_delete && ui.button(tr("Удалить тему", "Delete theme")).clicked() {
                self.delete = Some(selected_id.clone());
            }
        });
        self.preview = preview;
        ui.separator();

        self.overrides(ui);
        ui.horizontal_wrapped(|ui| {
            #[cfg(not(target_os = "android"))]
            if ui
                .button(tr("Открыть папку тем", "Open themes folder"))
                .clicked()
            {
                self.error = self.open_folder().err();
            }
            if ui
                .button(tr("Обновить список тем", "Refresh themes"))
                .clicked()
            {
                self.manager.refresh();
                self.error = None;
            }
            if ui
                .button(tr("Импортировать тему", "Import theme"))
                .clicked()
            {
                document = Some(Document::Import);
            }
            if ui
                .button(tr(
                    "Восстановить стандартное оформление",
                    "Restore default appearance",
                ))
                .clicked()
            {
                self.manager.preferences = Default::default();
                self.preview = None;
                self.accent_input = None;
                self.notice = None;
                self.error = None;
            }
        });
        if let Some(replacement) = &self.replace {
            ui.label(format!(
                "{} «{}»?",
                tr("Заменить тему", "Replace theme"),
                replacement.name
            ));
            ui.horizontal(|ui| {
                if ui.button(tr("Заменить", "Replace")).clicked()
                    && let Some(replacement) = self.replace.take()
                {
                    match self.manager.replace(replacement) {
                        Ok(id) => self.imported(id),
                        Err(error) => self.error = Some(error),
                    }
                }
                if ui.button(tr("Отмена", "Cancel")).clicked() {
                    self.replace = None;
                }
            });
        }
        if let Some(id) = self.delete.clone() {
            if let Some(entry) = self.manager.entry(&id) {
                ui.label(format!(
                    "{} «{}»?",
                    tr("Удалить тему", "Delete theme"),
                    entry.theme.metadata.name
                ));
            }
            ui.horizontal(|ui| {
                if ui.button(tr("Удалить", "Delete")).clicked() {
                    self.error = self.manager.delete(&id).err();
                    if self.error.is_none() {
                        self.preview = None;
                        self.notice = None;
                        commit = true;
                    }
                    self.delete = None;
                }
                if ui.button(tr("Отмена", "Cancel")).clicked() {
                    self.delete = None;
                }
            });
        }
        if let Some((ru, en)) = self.notice {
            ui.colored_label(theme::chrome(ui.ctx()).success, tr(ru, en));
        }
        if let Some(error) = self.error {
            ui.colored_label(theme::chrome(ui.ctx()).error, error_label(error));
        }
        #[cfg(target_os = "android")]
        if self.pending {
            ui.spinner();
            document = None;
        }
        if (commit || self.manager.preferences != old)
            && let Err(error) = self.manager.save()
        {
            self.error = Some(error);
        }
        document
    }

    fn overrides(&mut self, ui: &mut Ui) {
        let looks = &mut self.manager.preferences;
        ui.checkbox(
            &mut looks.use_custom_accent,
            tr("Свой акцентный цвет", "Custom accent color"),
        );
        if looks.use_custom_accent {
            ui.horizontal_wrapped(|ui| {
                let color = looks.custom_accent.0;
                let mut rgb = [color.r(), color.g(), color.b()];
                if ui.color_edit_button_srgb(&mut rgb).changed() {
                    let [r, g, b] = rgb;
                    looks.custom_accent.0 = Color32::from_rgb(r, g, b);
                    self.accent_input = None;
                }
                let input = self
                    .accent_input
                    .get_or_insert_with(|| looks.custom_accent.hex());
                let edit = ui.add(
                    TextEdit::singleline(input)
                        .desired_width(88.0)
                        .char_limit(7),
                );
                let set_hex = ui.button(tr("Задать HEX", "Set HEX")).clicked();
                if edit.lost_focus() || set_hex {
                    if let Some(color) = Color::parse(input) {
                        looks.custom_accent = color;
                        self.error = None;
                    } else {
                        self.error = Some(Error::Format);
                    }
                }
                if ui.button(tr("Цвет темы", "Theme color")).clicked() {
                    looks.use_custom_accent = false;
                    self.accent_input = None;
                }
            });
        }
        ui.checkbox(
            &mut looks.use_custom_rounding,
            tr("Своё скругление", "Custom rounding"),
        );
        if looks.use_custom_rounding {
            ui.add(
                Slider::new(&mut looks.custom_rounding, 0.0..=16.0)
                    .step_by(1.0)
                    .suffix(" px"),
            );
        }
    }

    #[cfg(not(target_os = "android"))]
    fn open_folder(&self) -> Result<(), Error> {
        let path = self
            .manager
            .directory
            .user
            .as_ref()
            .ok_or(Error::Unavailable)?;
        std::fs::create_dir_all(path).map_err(|_| Error::Io)?;
        let program = if cfg!(target_os = "windows") {
            "explorer.exe"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        std::process::Command::new(program)
            .arg(path)
            .spawn()
            .map_err(|_| Error::Io)?;
        Ok(())
    }

    fn export_id(&self) -> &str {
        self.preview
            .as_deref()
            .unwrap_or(&self.manager.preferences.theme_id)
    }
}

impl Viewer {
    pub(super) fn appearance_ui(&mut self, ui: &mut Ui) {
        let before = self.appearance.manager.effective();
        let mode = self.appearance.manager.active().theme.metadata.dark;
        let action = self.appearance.ui(ui);
        if before != self.appearance.manager.effective()
            || mode != self.appearance.manager.active().theme.metadata.dark
        {
            self.appearance.apply(ui.ctx(), self.touch_ui);
            self.mouse.refresh_icons(ui.ctx());
        }
        if let Some(action) = action {
            self.appearance_document(action);
            ui.ctx().request_repaint();
        }
    }

    #[cfg(not(target_os = "android"))]
    fn appearance_document(&mut self, action: Document) {
        let source = match action {
            Document::Import => ImportSource::ThemeFile,
            Document::Export => ImportSource::ThemeExportFolder,
        };
        self.picker = Some(FilePicker::new(self.last_directory.clone(), source));
    }

    #[cfg(target_os = "android")]
    fn appearance_document(&mut self, action: Document) {
        let result = match action {
            Document::Import => crate::android::pick_theme(),
            Document::Export => {
                let id = self.appearance.export_id();
                let Some(entry) = self.appearance.manager.entry(id) else {
                    return;
                };
                crate::android::export_theme(format!("theme-{id}.toml"), &entry.bytes)
            }
        };
        self.appearance.pending = result.is_ok();
        self.appearance.error = result.err().map(|_| Error::Io);
    }

    #[cfg(not(target_os = "android"))]
    pub(super) fn appearance_file(
        &mut self,
        ctx: &Context,
        source: ImportSource,
        path: &std::path::Path,
    ) {
        let before = self.appearance.manager.effective();
        match source {
            ImportSource::ThemeFile => self.appearance.import(theme::read_theme(path)),
            ImportSource::ThemeExportFolder => {
                self.appearance.error = self
                    .appearance
                    .manager
                    .export(self.appearance.export_id(), path)
                    .err();
                if self.appearance.error.is_none() {
                    self.appearance.notice = Some(("Тема экспортирована.", "Theme exported."));
                }
            }
            _ => {}
        }
        if before != self.appearance.manager.effective() {
            self.appearance.apply(ctx, self.touch_ui);
            self.mouse.refresh_icons(ctx);
        }
    }

    #[cfg(target_os = "android")]
    pub(super) fn poll_appearance(&mut self, ctx: &Context) {
        use crate::android::ThemeDocument;
        if !self.appearance.pending {
            return;
        }
        self.appearance.pending = false;
        match crate::android::poll_theme() {
            Ok(ThemeDocument::Pending) => {
                self.appearance.pending = true;
                ctx.request_repaint_after(Duration::from_millis(150));
            }
            Ok(ThemeDocument::Cancelled) => {}
            Ok(ThemeDocument::Imported(bytes)) => self.appearance.import(Ok(bytes)),
            Ok(ThemeDocument::Exported) => {
                self.appearance.notice = Some(("Тема экспортирована.", "Theme exported."));
            }
            Ok(ThemeDocument::TooLarge) => self.appearance.error = Some(Error::TooLarge),
            Err(_) => self.appearance.error = Some(Error::Io),
        }
    }
}

fn preview_palette(ui: &mut Ui, colors: theme::Palette) {
    Frame::new()
        .fill(colors.background)
        .stroke(Stroke::new(colors.border_width, colors.border))
        .corner_radius(colors.rounding)
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            Frame::new()
                .fill(colors.surface)
                .corner_radius(colors.rounding)
                .inner_margin(Margin::same(5))
                .show(ui, |ui| {
                    ui.label(RichText::new(tr("Цвет текста", "Text color")).color(colors.text));
                });
            ui.horizontal_wrapped(|ui| {
                for (title, fill, text) in [
                    (tr("Акцент", "Accent"), colors.accent, colors.accent_text),
                    (
                        tr("Выделение", "Selection"),
                        colors.selection,
                        colors.selection_text,
                    ),
                    (tr("Информация", "Info"), colors.surface_alt, colors.info),
                    (tr("Готово", "Success"), colors.surface_alt, colors.success),
                    (
                        tr("Внимание", "Warning"),
                        colors.surface_alt,
                        colors.warning,
                    ),
                    (tr("Ошибка", "Error"), colors.surface_alt, colors.error),
                ] {
                    pill(ui, title, text, fill);
                }
            });
        });
}

fn error_label(error: Error) -> &'static str {
    match error {
        Error::TooLarge => tr(
            "Файл темы превышает 64 КиБ.",
            "The theme file exceeds 64 KiB.",
        ),
        Error::Utf8 => tr(
            "Файл темы должен быть в UTF-8.",
            "The theme file must use UTF-8.",
        ),
        Error::Format => tr(
            "Проверьте поля TOML и цвета в формате #RRGGBB.",
            "Check the TOML fields and #RRGGBB colors.",
        ),
        Error::Version => tr(
            "Эта версия формата темы не поддерживается.",
            "This theme format version is unsupported.",
        ),
        Error::Metadata => tr(
            "Проверьте идентификатор и описание темы.",
            "Check the theme identifier and description.",
        ),
        Error::Style => tr(
            "Допустимое скругление 0–16, толщина рамки 0–4.",
            "Rounding must be 0–16 and border width 0–4.",
        ),
        Error::BuiltIn => tr(
            "Этот идентификатор принадлежит встроенной теме.",
            "This identifier belongs to a built-in theme.",
        ),
        Error::Conflict => tr(
            "Файл уже существует или изменён. Обновите список тем.",
            "The file already exists or has changed. Refresh the theme list.",
        ),
        Error::Io => tr(
            "Не удалось прочитать или сохранить файл.",
            "Could not read or save the file.",
        ),
        Error::Unavailable => tr(
            "Каталог тем недоступен.",
            "The themes folder is unavailable.",
        ),
    }
}
