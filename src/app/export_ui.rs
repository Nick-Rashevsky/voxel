use super::*;
use crate::export::{self, Destination, Drive, ExportStatus, Progress, Study};
use std::path::{Component, Path};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Format {
    #[default]
    Zip,
    Folder,
    #[cfg(windows)]
    Disc,
}

struct Job {
    progress: Arc<Progress>,
    from_vault: bool,
}

pub(super) struct ExportPanel {
    anonymize: bool,
    studies: Vec<Study>,
    format: Format,
    folder: String,
    name: String,
    drives: Option<Vec<Drive>>,
    drive: Option<String>,
    scanning: bool,
    job: Option<Job>,
    done: bool,
    details: String,
    error: String,
}

impl ExportPanel {
    pub(super) fn set_folder(&mut self, path: &Path) {
        self.folder = path.to_string_lossy().into_owned();
        self.error.clear();
    }

    pub(super) fn set_drives(&mut self, result: Result<Vec<Drive>>) {
        if !self.scanning {
            return;
        }
        self.scanning = false;
        match result {
            Ok(drives) => {
                if self
                    .drive
                    .as_ref()
                    .is_none_or(|id| !drives.iter().any(|d| d.id == *id))
                {
                    self.drive = drives.first().map(|drive| drive.id.clone());
                }
                self.drives = Some(drives);
            }
            Err(error) => {
                self.error = format!("{error:#}");
                self.drives = Some(Vec::new());
            }
        }
    }

    pub(super) fn burning(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.progress.burning.load(Ordering::Relaxed))
    }

    pub(super) fn cancel_vault(&self) {
        if let Some(job) = &self.job
            && job.from_vault
            && !self.burning()
        {
            job.progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn finish(&mut self, result: Result<u64>) {
        self.job = None;
        match result {
            Ok(count) => {
                self.done = true;
                self.details = localized_format!(
                    "Экспорт завершён · {count} объектов DICOM",
                    "Export complete · {count} DICOM objects"
                );
            }
            Err(error) => self.error = format!("{error:#}"),
        }
    }

    fn destination(&self) -> Result<Destination> {
        #[cfg(windows)]
        if self.format == Format::Disc {
            return self
                .drive
                .as_ref()
                .cloned()
                .map(Destination::Disc)
                .ok_or_else(|| {
                    anyhow::anyhow!("{}", tr("Выберите привод", "Select an optical drive"))
                });
        }
        let folder = PathBuf::from(self.folder.trim());
        anyhow::ensure!(
            folder.is_dir(),
            "{}",
            tr("Укажите существующую папку", "Select an existing folder")
        );
        let name = self.name.trim();
        let mut components = Path::new(name).components();
        anyhow::ensure!(
            matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none(),
            "{}",
            tr(
                "Укажите имя файла или папки без пути",
                "Enter a file or folder name without a path"
            )
        );
        let path = folder.join(name);
        if self.format == Format::Zip {
            let path = if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
            {
                path
            } else {
                folder.join(format!("{name}.zip"))
            };
            Ok(Destination::Zip(path))
        } else {
            Ok(Destination::Folder(path))
        }
    }
}

impl Viewer {
    pub(super) fn export_current(&mut self) {
        let Some(key) = self.inspected_series().map(|series| series.key.clone()) else {
            return;
        };
        let Some(source) = self.series_source(&key) else {
            return;
        };
        if let Source::Cache(study) = &source
            && let Some(server) =
                self.pacs.cache.iter().find_map(|((server, _, _), other)| {
                    Arc::ptr_eq(study, other).then_some(*server)
                })
            && let Some(selection) = self.pacs_export_study(server, &key.study)
        {
            self.begin_export(vec![selection]);
        } else if matches!(source, Source::Folder(_) | Source::Local(_)) {
            self.begin_export(vec![local_study(
                &key.study,
                &[&self.folder_catalog, &self.catalog],
            )]);
        } else {
            self.begin_export(vec![Study {
                uid: key.study,
                sources: vec![source],
            }]);
        }
    }

    pub(super) fn export_local(&mut self, uid: &str) {
        self.begin_export(vec![local_study(uid, &[self.browser_catalog()])]);
    }

    pub(super) fn pacs_export_study(&self, server: usize, uid: &str) -> Option<Study> {
        let full = self
            .pacs
            .cache
            .get(&(server, uid.to_owned(), None))
            .filter(|study| study.complete);
        let sources = if let Some(study) = full {
            vec![Source::Cache(study.clone())]
        } else {
            self.pacs
                .cache
                .iter()
                .filter(|((owner, study, _), _)| *owner == server && study == uid)
                .map(|(_, study)| Source::Cache(study.clone()))
                .collect::<Vec<_>>()
        };
        (!sources.is_empty()).then(|| Study {
            uid: uid.to_owned(),
            sources,
        })
    }

    pub(super) fn begin_export(&mut self, studies: Vec<Study>) {
        if studies.is_empty() || self.export.is_some() {
            return;
        }
        let folder = self
            .last_directory
            .clone()
            .filter(|dir| dir.is_dir())
            .or_else(FilePicker::home)
            .unwrap_or_else(|| PathBuf::from("."));
        self.export = Some(ExportPanel {
            studies,
            format: Format::Zip,
            anonymize:false,
            folder: folder.to_string_lossy().into_owned(),
            name: chrono::Local::now()
                .format("Voxel-%Y%m%d-%H%M%S")
                .to_string(),
            drives: None,
            drive: None,
            scanning: false,
            job: None,
            done: false,
            details: String::new(),
            error: String::new(),
        });
    }

    pub(super) fn export_modal(&mut self, ctx: &Context) {
        let Some(panel) = &mut self.export else {
            return;
        };
        if let Some(job) = &panel.job
            && ctx.input(|input| input.viewport().close_requested())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if !panel.burning() {
                job.progress.cancel.store(true, Ordering::Relaxed);
            }
        }
        if self.picker.is_some() {
            return;
        }
        let mut browse = false;
        #[cfg(windows)]
        let mut refresh = false;
        #[cfg(not(windows))]
        let refresh = false;
        let mut start = false;
        let dialog = viewer_modal("export").frame(modal_frame(ctx)).show(ctx, |ui| {
            ui.set_width(510.0);
            dialog_title(ui, tr("Экспорт исследований", "Export studies"), "DICOM");
            ui.add_space(9.0);
            if let Some(job) = &panel.job {
                let objects = job.progress.objects.load(Ordering::Relaxed);
                let mib = job.progress.bytes.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
                let writing = panel.burning();
                let cancelling = job.progress.cancel.load(Ordering::Relaxed);
                let (stage, fraction) = match job.progress.status() {
                    ExportStatus::Scanning => (tr("Подсчёт объёма DICOM…", "Counting DICOM bytes…"), None),
                    ExportStatus::Copying(fraction) => (if panel.anonymize {tr("Обезличивание копий DICOM…","De-identifying DICOM copies…")} else {tr("Копирование исходных DICOM…", "Copying original DICOM files…")}, Some(fraction.min(0.99))),
                    ExportStatus::Finishing => (tr("Завершение подготовки…", "Finishing preparation…"), Some(0.99)),
                    #[cfg(windows)]
                    ExportStatus::Disc(status) => match status {
                        export::DiscStatus::Preparing => (tr("Подготовка привода…", "Preparing the drive…"), None),
                        export::DiscStatus::Writing(fraction) => (tr("Запись CD/DVD…", "Writing CD/DVD…"), fraction),
                        export::DiscStatus::Finalizing => (tr("Закрытие диска…", "Finalizing the disc…"), None),
                        export::DiscStatus::Verifying => (tr("Проверка диска…", "Verifying the disc…"), None),
                    },
                };
                ui.label(if cancelling { tr("Отмена…", "Cancelling…") } else { stage });
                export_progress(ui, fraction);
                ui.small(localized_format!("{objects} объектов · {mib:.1} МиБ", "{objects} objects · {mib:.1} MiB"));
                if ui.add_enabled(!writing && !cancelling, Button::new(tr("Отмена", "Cancel"))).clicked() {
                    job.progress.cancel.store(true, Ordering::Relaxed);
                }
                ctx.request_repaint_after(Duration::from_millis(150));
                return;
            }
            if panel.done {
                ui.colored_label(theme::chrome(ctx).accent, &panel.details);
                export_progress(ui, Some(1.0));
                if ui.button(tr("Закрыть", "Close")).clicked() { ui.close(); }
                return;
            }
            let count = panel.studies.len();
            ui.label(localized_format!("Исследований {count}", "Studies {count}"));
            let partial = panel.studies.iter().any(|study| study.sources.iter().any(|source| {
                matches!(source, Source::Cache(cache) if !cache.complete || cache.requested_series.is_some())
            }));
            if partial {
                ui.small(tr("Из PACS-кэша будут экспортированы полученные серии.", "Export includes the series received from PACS."));
            }
            ui.checkbox(&mut panel.anonymize, tr("Анонимизировать исследование", "Anonymize study"));
            if panel.anonymize {
                ui.colored_label(ui.visuals().warn_fg_color, tr(
                    "Будут очищены метаданные копий DICOM. Надписи в пикселях и особенности анатомии могут идентифицировать человека. Полная анонимность не гарантируется. Проверьте копии перед передачей.",
                    "DICOM metadata will be cleaned in the copies. Burned-in text and anatomy may identify a person. Full anonymity is not guaranteed. Inspect the copies before sharing."));
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut panel.format, Format::Zip, "ZIP");
                ui.selectable_value(&mut panel.format, Format::Folder, tr("Папка DICOM", "DICOM folder"));
                #[cfg(windows)]
                ui.selectable_value(&mut panel.format, Format::Disc, "CD/DVD");
            });
            #[cfg(windows)]
            if panel.format == Format::Disc {
                ui.label(tr("Вставьте чистый записываемый CD/DVD.", "Insert a blank recordable CD/DVD."));
                ui.horizontal(|ui| {
                    let selectable = panel.drives.as_deref().unwrap_or_default();
                    let selected = selectable.iter().find(|drive| panel.drive.as_ref() == Some(&drive.id));
                    ComboBox::from_id_salt("optical-drive")
                        .selected_text(selected.map_or(tr("Выберите привод", "Select an optical drive"), |d| d.label.as_str()))
                        .show_ui(ui, |ui| {
                            for drive in selectable {
                                ui.selectable_value(&mut panel.drive, Some(drive.id.clone()), &drive.label);
                            }
                        });
                    refresh = ui.add_enabled(!panel.scanning, Button::new(tr("Обновить", "Refresh"))).clicked();
                    if panel.scanning { ui.spinner(); }
                });
                if panel.drives.is_none() && !panel.scanning { refresh = true; }
                if panel.drives.as_ref().is_some_and(Vec::is_empty) && !panel.scanning {
                    ui.small(tr("Записывающие приводы не найдены", "No optical writers found"));
                }
            } else {
                export_path_fields(ui, panel, &mut browse);
            }
            #[cfg(not(windows))]
            export_path_fields(ui, panel, &mut browse);

            if !panel.error.is_empty() { ui.colored_label(theme::chrome(ctx).error, &panel.error); }
            ui.horizontal(|ui| {
                let label = match panel.format {
                    Format::Zip | Format::Folder => tr("Экспортировать", "Export"),
                    #[cfg(windows)]
                    Format::Disc => tr("Записать диск", "Write disc"),
                };
                let ready = match panel.format {
                    Format::Zip | Format::Folder => true,
                    #[cfg(windows)]
                    Format::Disc => panel.drive.is_some() && !panel.scanning,
                };
                start = ui.add_enabled_ui(ready, |ui| action(ui, label, None, true)).inner.clicked();
                if ui.button(tr("Закрыть", "Close")).clicked() { ui.close(); }
            });
        });
        if dialog.should_close() && panel.job.is_none() {
            self.export = None;
        } else if browse {
            self.picker = Some(FilePicker::new(
                Some(PathBuf::from(&panel.folder)),
                ImportSource::ExportFolder,
            ));
        } else if refresh {
            panel.scanning = true;
            panel.error.clear();
            self.task(ctx, || Message::ExportDrives(export::drives()));
        } else if start {
            match panel.destination() {
                Ok(destination) => {
                    let progress = Arc::new(Progress::for_export(panel.anonymize));
                    let from_vault = panel
                        .studies
                        .iter()
                        .flat_map(|study| &study.sources)
                        .any(|source| matches!(source, Source::Vault { .. }));
                    panel.job = Some(Job {
                        progress: progress.clone(),
                        from_vault,
                    });
                    panel.error.clear();
                    let studies = panel.studies.clone();
                    self.task(ctx, move || {
                        Message::Exported(export::run(&studies, destination, &progress))
                    });
                }
                Err(error) => panel.error = format!("{error:#}"),
            }
        }
    }
}

fn export_progress(ui: &mut Ui, fraction: Option<f32>) {
    let colors = theme::chrome(ui.ctx());
    if let Some(fraction) = fraction {
        ui.add(
            ProgressBar::new(fraction)
                .desired_height(19.0)
                .corner_radius(colors.rounding)
                .fill(colors.selection)
                .show_percentage(),
        );
    } else {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 12.0), Sense::hover());
        let phase = ui.input(|input| (input.time * 0.9).rem_euclid(2.0)) as f32;
        let start = (1.0 - (phase - 1.0).abs()) * bar.width() * 0.8;
        let segment = Rect::from_min_size(
            bar.min + vec2(start, 0.0),
            vec2(bar.width() * 0.2, bar.height()),
        );
        ui.painter()
            .rect_filled(bar, colors.rounding, colors.background);
        ui.painter()
            .rect_filled(segment, colors.rounding, colors.accent);
    }
}

fn local_study(uid: &str, catalogs: &[&Catalog]) -> Study {
    let mut paths = BTreeSet::new();
    let mut sources = Vec::new();
    for catalog in catalogs {
        for (key, _) in catalog.series_in(uid) {
            match catalog.source(key) {
                Some(Source::Local(local)) => paths.extend(local.iter().cloned()),
                Some(Source::Folder(entries))
                    if !sources.iter().any(|source| {
                        matches!(source, Source::Folder(other) if Arc::ptr_eq(other, &entries))
                    }) =>
                {
                    sources.push(Source::Folder(entries));
                }
                _ => {}
            }
        }
    }
    if !paths.is_empty() {
        sources.push(Source::Local(paths.into_iter().collect::<Vec<_>>().into()));
    }
    Study {
        uid: uid.to_owned(),
        sources,
    }
}

fn export_path_fields(ui: &mut Ui, panel: &mut ExportPanel, browse: &mut bool) {
    ui.horizontal(|ui| {
        ui.label(tr("Папка назначения", "Destination folder"));
        *browse = ui.button(tr("Обзор…", "Browse…")).clicked();
    });
    ui.add_sized(
        [ui.available_width(), 26.0],
        TextEdit::singleline(&mut panel.folder),
    );
    ui.horizontal(|ui| {
        ui.label(tr("Имя", "Name"));
        ui.text_edit_singleline(&mut panel.name);
    });
}
