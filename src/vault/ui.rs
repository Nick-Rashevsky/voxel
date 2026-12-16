use super::{Import, Index, Progress, Session};
use crate::{
    catalog::{ROW_HEIGHT, StudyRow, StudyTable, table_row},
    dicom::{self, PatientInfo},
    i18n::{config_directory, localized_format, tr},
    study::{SeriesKey, Timestamp, TimestampKind},
};
use anyhow::Result;
use eframe::egui::{self, Button, ScrollArea, Ui};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed},
};
use zeroize::Zeroizing;

#[derive(Default)]
pub struct Inventory {
    studies: Vec<Study>,
    physical: u64,
    raw: u64,
    stored: u64,
    level: i32,
    recovered: bool,
}

struct Study {
    uid: String,
    patient: PatientInfo,
    title: String,
    stamp: Option<Timestamp>,
    areas: BTreeSet<String>,
    area: String,
    modalities: BTreeSet<String>,
    series: BTreeMap<String, Series>,
    search: String,
}

impl Study {
    fn row(&self) -> StudyRow<'_> {
        StudyRow {
            patient: &self.patient,
            area: &self.area,
            stamp: self.stamp.as_ref(),
            modalities: &self.modalities,
            title: &self.title,
        }
    }
}

#[derive(Default)]
struct Series {
    title: String,
    modality: String,
    count: u64,
    raw: u64,
    stored: u64,
    imported: String,
    partial: bool,
}

impl Inventory {
    pub fn read(vault: &super::Vault) -> Self {
        let Index {
            instances,
            series,
            compression,
        } = &vault.index;
        let mut studies = BTreeMap::new();
        let mut inventory = Self {
            physical: vault.physical,
            level: *compression,
            recovered: vault.recovered,
            ..Self::default()
        };
        for item in instances.values() {
            inventory.raw += item.bytes;
            inventory.stored += item.stored;
            let meta = &item.metadata;
            let study = studies.entry(meta.study.clone()).or_insert_with(|| Study {
                uid: meta.study.clone(),
                patient: PatientInfo::default(),
                stamp: None,
                areas: BTreeSet::new(),
                area: String::new(),
                modalities: BTreeSet::new(),
                title: String::new(),
                series: BTreeMap::new(),
                search: String::new(),
            });
            study.patient.fill_missing(PatientInfo {
                name: dicom::patient_name(&meta.patient_name),
                id: (!meta.patient_id.is_empty()).then(|| meta.patient_id.clone()),
                born: (!meta.birth_date.is_empty()).then(|| dicom::readable_date(&meta.birth_date)),
                sex: (!meta.sex.is_empty()).then(|| meta.sex.clone()),
                ..PatientInfo::default()
            });
            if study.title.is_empty() {
                study.title.clone_from(&meta.description);
            }
            if !meta.area.is_empty() {
                study.areas.insert(meta.area.clone());
            }
            if !meta.modality.is_empty() {
                study.modalities.insert(meta.modality.clone());
            }
            if let Some(stamp) = Timestamp::new(&meta.date, Some(&meta.time), TimestampKind::Study)
                && study
                    .stamp
                    .as_ref()
                    .is_none_or(|old| stamp.should_replace(old))
            {
                study.stamp = Some(stamp);
            }
            let entry = study.series.entry(meta.series.clone()).or_default();
            entry.count += 1;
            entry.raw += item.bytes;
            entry.stored += item.stored;
            if entry.title.is_empty() {
                entry.title.clone_from(&meta.series_description);
            }
            if entry.modality.is_empty() {
                entry.modality.clone_from(&meta.modality);
            }
        }
        for (_, mut study) in studies {
            study.area = study
                .areas
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            study.search = format!(
                "{} {} {} {} {}",
                study.patient.name.as_deref().unwrap_or_default(),
                study.patient.id.as_deref().unwrap_or_default(),
                study.title,
                study.area,
                study.uid
            )
            .to_lowercase();
            for (uid, entry) in &mut study.series {
                if let Some(status) = series.get(uid) {
                    entry.imported.clone_from(&status.imported);
                    entry.partial = status.remote
                        && if let Some(expected) = status.expected {
                            entry.count < expected
                        } else {
                            !status.complete
                        };
                }
            }
            inventory.studies.push(study);
        }
        inventory
    }
}

pub enum Operation {
    Import(Import),
    Delete(String),
    Verify,
    Compact,
    Compress(i32),
    Password(Zeroizing<String>, Zeroizing<String>),
}

pub enum Action {
    Access {
        path: PathBuf,
        password: Zeroizing<String>,
        create: bool,
        level: i32,
    },
    BrowseContainer(bool),
    ImportFiles,
    ImportCurrent(bool),
    Open(String, Option<String>),
    Export(String),
    Run(Operation),
    Lock,
}

pub struct Panel {
    pub open: bool,
    pub session: Option<Session>,
    pub inventory: Inventory,
    pub progress: Option<Arc<Progress>>,
    pub pending: VecDeque<Import>,
    pub status: String,
    pub path: String,
    pub automatic: bool,
    pub locked: bool,
    pub loading: bool,
    password: Zeroizing<String>,
    new_password: Zeroizing<String>,
    confirm_password: Zeroizing<String>,
    create: bool,
    level: i32,
    query: String,
    date: String,
    modality: String,
    selected: Option<String>,
    table: StudyTable,
    confirm_delete: Option<String>,
}

fn preferences_path() -> Result<PathBuf> {
    config_directory()
        .map(|dir| dir.join("vault-auto.json"))
        .ok_or_else(|| anyhow::anyhow!("Configuration folder unavailable"))
}

fn save_automatic(value: bool) -> Result<()> {
    let path = preferences_path()?;
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(temp.as_file_mut(), &value)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

impl Panel {
    pub fn new() -> Self {
        let automatic = preferences_path()
            .ok()
            .and_then(|p| fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(false);
        Self {
            automatic,
            level: 3,
            open: false,
            create: false,
            session: None,
            loading: false,
            locked: false,
            inventory: Inventory::default(),
            progress: None,
            pending: VecDeque::new(),
            status: String::new(),
            path: String::new(),
            password: Zeroizing::default(),
            new_password: Zeroizing::default(),
            confirm_password: Zeroizing::default(),
            query: String::new(),
            date: String::new(),
            modality: String::new(),
            selected: None,
            table: StudyTable::default(),
            confirm_delete: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.progress.is_some() || self.loading
    }

    pub fn clear(&mut self) {
        self.session = None;
        self.inventory = Inventory::default();
        self.status.clear();
        self.pending.clear();
        self.query.clear();
        self.date.clear();
        self.modality.clear();
        self.selected = None;
        self.confirm_delete = None;
        self.locked = true;
        self.clear_passwords();
    }

    pub fn clear_passwords(&mut self) {
        self.password = Zeroizing::default();
        self.new_password = Zeroizing::default();
        self.confirm_password = Zeroizing::default();
    }

    pub fn ui(&mut self, ui: &mut Ui, current: Option<&SeriesKey>) -> Option<Action> {
        let mut action = None;
        let mut automatic = self.automatic;
        if ui
            .checkbox(
                &mut automatic,
                tr(
                    "Автоматически сохранять исследования из PACS в локальном хранилище",
                    "Automatically archive retrieved PACS objects in local storage",
                ),
            )
            .changed()
        {
            match save_automatic(automatic) {
                Ok(()) => self.automatic = automatic,
                Err(error) => self.status = format!("{error:#}"),
            }
        }
        if let Some(progress) = &self.progress {
            let bytes = progress.bytes.load(Relaxed);
            let total = progress.total.load(Relaxed);
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(format!(
                    "{} · {} · {}",
                    tr("Выполняется операция", "Operation in progress"),
                    units(bytes),
                    progress.items.load(Relaxed)
                ));
                if ui.button(tr("Отмена", "Cancel")).clicked() {
                    progress.cancel.store(true, Relaxed);
                }
            });
            if total > 0 {
                ui.add(egui::ProgressBar::new(bytes as f32 / total as f32));
            }
        }
        if self.loading {
            ui.spinner();
        }
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        ui.separator();
        if self.session.is_none() {
            ui.add_enabled_ui(!self.busy(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(if self.locked {
                        tr("Заблокировано", "Locked")
                    } else {
                        tr("Закрыто", "Closed")
                    });
                    ui.selectable_value(&mut self.create, false, tr("Открыть", "Open"));
                    ui.selectable_value(&mut self.create, true, tr("Создать", "Create"));
                });
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.path)
                            .hint_text("VoxelVault.vxl")
                            .desired_width(ui.available_width() - 100.0),
                    );
                    if ui.button(tr("Обзор…", "Browse…")).clicked() {
                        action = Some(Action::BrowseContainer(self.create));
                    }
                });
                ui.add(
                    egui::TextEdit::singleline(&mut *self.password)
                        .password(true)
                        .hint_text(tr("Пароль", "Password")),
                );
                if self.create {
                    ui.add(
                        egui::TextEdit::singleline(&mut *self.confirm_password)
                            .password(true)
                            .hint_text(tr("Подтвердите пароль", "Confirm password")),
                    );
                    level_slider(ui, &mut self.level);
                }
                let valid = !self.path.trim().is_empty()
                    && !self.password.is_empty()
                    && (!self.create || *self.confirm_password == *self.password);
                if ui
                    .add_enabled(
                        valid,
                        Button::new(if self.create {
                            tr("Создать хранилище", "Create vault")
                        } else {
                            tr("Разблокировать", "Unlock")
                        }),
                    )
                    .clicked()
                {
                    let mut path = PathBuf::from(self.path.trim());
                    if self.create && path.extension().is_none() {
                        path.set_extension("vxl");
                    }
                    action = Some(Action::Access {
                        path,
                        password: std::mem::take(&mut self.password),
                        create: self.create,
                        level: self.level,
                    });
                    self.clear_passwords();
                }
            });
            return action;
        }
        ui.label(format!("{} · {}", tr("Открыто", "Unlocked"), self.path));
        if self.inventory.recovered {
            ui.label(tr(
                "Восстановлен предыдущий подтверждённый каталог",
                "Recovered the last readable committed catalog",
            ));
        }
        let busy = self.busy();
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (label, requested) in [
                    (tr("Импорт DICOM…", "Import DICOM…"), Action::ImportFiles),
                    (
                        tr("Проверить целостность", "Verify integrity"),
                        Action::Run(Operation::Verify),
                    ),
                    (tr("Заблокировать", "Lock"), Action::Lock),
                ] {
                    if ui.button(label).clicked() {
                        action = Some(requested);
                    }
                }
                if current.is_some() {
                    ui.menu_button(
                        tr("Сохранить из просмотра", "Save from viewer"),
                        |ui| {
                            if ui.button(tr("Текущую серию", "Current series")).clicked()
                            {
                                action = Some(Action::ImportCurrent(false));
                                ui.close();
                            }
                            if ui
                                .button(tr("Текущее исследование", "Current study"))
                                .clicked()
                            {
                                action = Some(Action::ImportCurrent(true));
                                ui.close();
                            }
                        },
                    );
                }
            });
            ui.collapsing(
                tr("Настройки хранилища", "Vault settings"),
                |ui| {
                    ui.horizontal(|ui| {
                        level_slider(ui, &mut self.level);
                        if ui
                            .add_enabled(
                                self.level != self.inventory.level,
                                Button::new(tr("Применить", "Apply")),
                            )
                            .clicked()
                        {
                            action = Some(Action::Run(Operation::Compress(self.level)));
                        }
                    });
                    ui.label(format!(
                        "{}: {} · {}: {} · {}: {}",
                        tr("Файл", "File"),
                        units(self.inventory.physical),
                        tr("Исходные данные", "Original"),
                        units(self.inventory.raw),
                        tr("Активные блоки", "Live blocks"),
                        units(self.inventory.stored)
                    ));
                    if ui
                        .button(tr(
                            "Перестроить и освободить место",
                            "Rebuild and reclaim space",
                        ))
                        .clicked()
                    {
                        action = Some(Action::Run(Operation::Compact));
                    }
                    ui.collapsing(
                        tr("Изменить пароль", "Change password"),
                        |ui| {
                            for (value, hint) in [
                                (&mut self.password, tr("Текущий пароль", "Current password")),
                                (&mut self.new_password, tr("Новый пароль", "New password")),
                                (
                                    &mut self.confirm_password,
                                    tr("Подтвердите пароль", "Confirm password"),
                                ),
                            ] {
                                ui.add(
                                    egui::TextEdit::singleline(&mut **value)
                                        .password(true)
                                        .hint_text(hint),
                                );
                            }
                            let valid = !self.password.is_empty()
                                && !self.new_password.is_empty()
                                && *self.new_password == *self.confirm_password;
                            if ui
                                .add_enabled(
                                    valid,
                                    Button::new(tr("Сменить пароль", "Change password")),
                                )
                                .clicked()
                            {
                                action = Some(Action::Run(Operation::Password(
                                    std::mem::take(&mut self.password),
                                    std::mem::take(&mut self.new_password),
                                )));
                                self.clear_passwords();
                            }
                        },
                    );
                },
            );
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.query).hint_text(tr(
                    "Пациент, ID или описание исследования",
                    "Patient, ID or study description",
                )));
                ui.add(
                    egui::TextEdit::singleline(&mut self.date)
                        .hint_text(tr("Дата ГГГГ-ММ-ДД", "Date YYYY-MM-DD"))
                        .desired_width(120.0),
                );
                let values: BTreeSet<_> = self
                    .inventory
                    .studies
                    .iter()
                    .flat_map(|study| study.modalities.iter().map(String::as_str))
                    .collect();
                egui::ComboBox::from_id_salt("vault-modality")
                    .selected_text(if self.modality.is_empty() {
                        tr("Все модальности", "All modalities")
                    } else {
                        &self.modality
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.modality,
                            String::new(),
                            tr("Все модальности", "All modalities"),
                        );
                        for value in values {
                            ui.selectable_value(&mut self.modality, value.to_owned(), value);
                        }
                    });
            });
            let query = self.query.trim().to_lowercase();
            let date = self.date.trim().replace('-', "");
            let widths = self.table.header(ui);
            let mut matches = self
                .inventory
                .studies
                .iter()
                .filter(|study| {
                    study.search.contains(&query)
                        && (date.is_empty()
                            || study
                                .stamp
                                .as_ref()
                                .is_some_and(|stamp| stamp.date.starts_with(&date)))
                        && (self.modality.is_empty() || study.modalities.contains(&self.modality))
                })
                .collect::<Vec<_>>();
            matches.sort_unstable_by(|a, b| {
                self.table
                    .compare(a.row(), b.row())
                    .then_with(|| a.uid.cmp(&b.uid))
            });
            if matches.is_empty() {
                ui.label(tr("Нет исследований", "No studies"));
            }
            ScrollArea::vertical()
                .id_salt("vault-studies")
                .auto_shrink([false, true])
                .max_height((ui.ctx().content_rect().height() * 0.40).max(120.0))
                .show_rows(ui, ROW_HEIGHT, matches.len(), |ui, range| {
                    for index in range {
                        let study = matches[index];
                        let count = study.series.len();
                        let detail = localized_format!("{count} сер.", "{count} series");
                        let row = table_row(
                            ui,
                            widths,
                            &study.uid,
                            study.row(),
                            &detail,
                            index,
                            self.selected.as_ref() == Some(&study.uid),
                        );
                        if row.clicked() {
                            self.selected = Some(study.uid.clone());
                            self.confirm_delete = None;
                        }
                        if row.double_clicked() {
                            action = Some(Action::Open(study.uid.clone(), None));
                        }
                    }
                });
            if let Some(study) = matches
                .iter()
                .find(|study| self.selected.as_ref() == Some(&study.uid))
            {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(tr("Открыть исследование", "Open study"))
                        .clicked()
                    {
                        action = Some(Action::Open(study.uid.clone(), None));
                    }
                    if ui.button(tr("Экспорт…", "Export…")).clicked() {
                        action = Some(Action::Export(study.uid.clone()));
                    }
                    if self.confirm_delete.as_ref() == Some(&study.uid) {
                        if ui
                            .button(tr("Подтвердить удаление", "Confirm deletion"))
                            .clicked()
                        {
                            action = Some(Action::Run(Operation::Delete(study.uid.clone())));
                            self.confirm_delete = None;
                        }
                        if ui.button(tr("Отмена", "Cancel")).clicked() {
                            self.confirm_delete = None;
                        }
                    } else if ui
                        .button(tr("Удалить исследование…", "Delete study…"))
                        .clicked()
                    {
                        self.confirm_delete = Some(study.uid.clone());
                    }
                });
                ScrollArea::vertical()
                    .id_salt("vault-series")
                    .max_height(120.0)
                    .show(ui, |ui| {
                        for (uid, series) in &study.series {
                            let label = format!(
                                "{} · {} · {} · {} → {}",
                                series.modality,
                                series.title,
                                series.count,
                                units(series.raw),
                                units(series.stored)
                            );
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .button(label)
                                    .on_hover_text(format!("{} · {}", uid, series.imported))
                                    .clicked()
                                {
                                    action =
                                        Some(Action::Open(study.uid.clone(), Some(uid.clone())));
                                }
                                if series.partial {
                                    ui.label(tr("Неполная серия", "Partial series"));
                                }
                            });
                        }
                    });
            }
        });
        action
    }

    pub fn accept_inventory(&mut self, inventory: Inventory) {
        self.level = inventory.level;
        self.inventory = inventory;
    }
}

fn level_slider(ui: &mut Ui, level: &mut i32) {
    ui.add(egui::Slider::new(level, 1..=9).text(tr("Сжатие Zstd", "Zstd compression")));
}

fn units(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}
