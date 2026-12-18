use crate::i18n::{localized_format, tr};
use crate::{
    dicom::{self, IndexedSeries, Library, ObjectLocation, PatientInfo, Series},
    pacs::CachedStudy,
    study::{SeriesKey, Timestamp, parse_date, parse_time},
};
use anyhow::Result;
use eframe::egui::*;
use std::{
    cmp::{Ordering, Reverse},
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

pub(crate) const ROW_HEIGHT: f32 = 48.0;

#[derive(Clone)]
pub enum Source {
    Local(Arc<[PathBuf]>),
    Folder(Arc<BTreeMap<SeriesKey, Vec<ObjectLocation>>>),
    Cache(Arc<CachedStudy>),
    Vault {
        session: std::sync::Weak<std::sync::Mutex<crate::vault::Vault>>,
        study: String,
        progress: Option<Arc<crate::vault::Progress>>,
    },
}

impl Source {
    pub fn load(&self, key: Option<&SeriesKey>) -> Result<Library> {
        match self {
            Self::Local(paths) => dicom::import_paths(paths, key.cloned()),
            Self::Folder(study) => match key {
                Some(key) => {
                    dicom::load_indexed(study.get(key).into_iter().flatten(), Some(key.clone()))
                }
                None => dicom::load_indexed(study.values().flatten(), None),
            },
            Self::Cache(study) => study.load(key),
            Self::Vault {
                session,
                study,
                progress,
            } => {
                let session = session
                    .upgrade()
                    .ok_or_else(|| anyhow::anyhow!("Voxel Vault locked"))?;
                let blank = crate::vault::Progress::default();
                crate::vault::load(
                    &session,
                    study,
                    key.map(|key| key.series.as_str()),
                    progress.as_deref().unwrap_or(&blank),
                )
            }
        }
    }
}

#[derive(Clone)]
pub struct CatalogSeries {
    source: Source,
    patient: PatientInfo,
    area: String,
    stamp: Option<Timestamp>,
    study: String,
    study_id: Option<String>,
    number: Option<i32>,
    title: String,
    pub modality: String,
    pub frames: usize,
}

impl CatalogSeries {
    pub fn title_label(&self) -> &str {
        dicom::series_description(&self.title)
    }

    fn new(series: &Series, source: Source) -> Self {
        Self {
            source,
            patient: series.patient.clone(),
            area: series.anatomy.clone(),
            stamp: series.recorded.clone(),
            study: series.study.clone(),
            study_id: series.study_id.clone(),
            number: series.number,
            title: series.title.clone(),
            modality: series.modality.clone(),
            frames: series.frames.len(),
        }
    }

    fn from_index<T>(series: &IndexedSeries<T>, source: Source) -> Self {
        Self {
            source,
            patient: series.patient.clone(),
            area: series.anatomy.clone(),
            stamp: series.recorded.clone(),
            study: series.study.clone(),
            study_id: series.study_id.clone(),
            number: series.number,
            title: series.title.clone(),
            modality: series.modality.clone(),
            frames: series.frames,
        }
    }
}

#[derive(Clone, Default)]
struct StudyEntry {
    series: BTreeMap<SeriesKey, CatalogSeries>,
    patient: PatientInfo,
    area: String,
    stamp: Option<Timestamp>,
    stamp_display: [String; 2],
    title: String,
    id: Option<String>,
    modalities: BTreeSet<String>,
    patient_index: String,
}

impl StudyEntry {
    fn update_summary(&mut self) {
        let mut patient = PatientInfo::default();
        let mut areas = BTreeSet::new();
        let mut stamp: Option<&Timestamp> = None;
        self.title.clear();
        self.id = None;
        self.modalities.clear();
        for entry in self.series.values() {
            patient.fill_missing(entry.patient.clone());
            if let Some(area) = nonblank(&entry.area) {
                areas.insert(area);
            }
            if let Some(candidate) = &entry.stamp
                && stamp.is_none_or(|old| candidate.should_replace(old))
            {
                stamp = Some(candidate);
            }
            if self.title.is_empty() {
                self.title.clone_from(&entry.study);
            }
            if self.id.is_none() {
                self.id.clone_from(&entry.study_id);
            }
            self.modalities.insert(entry.modality.clone());
        }
        self.area = areas.into_iter().collect::<Vec<_>>().join(", ");
        self.stamp = stamp.cloned();
        self.stamp_display = stamp.map_or_else(
            || ["—".into(), "—".into()],
            |stamp| {
                [
                    dicom::readable_date(&stamp.date),
                    stamp.readable_time().unwrap_or_else(|| "—".into()),
                ]
            },
        );
        self.patient_index = [patient.name.as_deref(), patient.born.as_deref()]
            .into_iter()
            .flatten()
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
            .join(" ");
        self.patient = patient;
    }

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

#[derive(Clone, Copy)]
pub(crate) struct StudyRow<'a> {
    pub patient: &'a PatientInfo,
    pub area: &'a str,
    pub stamp: Option<&'a Timestamp>,
    pub modalities: &'a BTreeSet<String>,
    pub title: &'a str,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Column {
    #[default]
    Id,
    Patient,
    Area,
    Date,
    Time,
    Modality,
    Study,
}

impl Column {
    const ALL: [Self; 7] = [
        Self::Id,
        Self::Patient,
        Self::Area,
        Self::Date,
        Self::Time,
        Self::Modality,
        Self::Study,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Id => tr("ID пациента", "Patient ID"),
            Self::Patient => tr("Пациент", "Patient"),
            Self::Area => tr("Область", "Region"),
            Self::Date => tr("Дата", "Date"),
            Self::Time => tr("Время", "Time"),
            Self::Modality => tr("Модальность", "Modality"),
            Self::Study => tr("Исследование", "Study"),
        }
    }

    fn compare(self, a: StudyRow<'_>, b: StudyRow<'_>, descending: bool) -> Ordering {
        match self {
            Self::Id => ordered(
                a.patient.id.as_deref(),
                b.patient.id.as_deref(),
                descending,
                natural_compare,
            ),
            Self::Patient => ordered(
                a.patient.name.as_deref(),
                b.patient.name.as_deref(),
                descending,
                |a, b| {
                    a.to_lowercase()
                        .replace('ё', "е")
                        .cmp(&b.to_lowercase().replace('ё', "е"))
                },
            ),
            Self::Area => ordered(nonblank(a.area), nonblank(b.area), descending, |a, b| {
                a.to_lowercase().cmp(&b.to_lowercase())
            }),
            Self::Date => ordered(a.stamp, b.stamp, descending, Timestamp::compare_local),
            Self::Time => ordered(
                a.stamp.and_then(|x| x.time.as_deref()),
                b.stamp.and_then(|x| x.time.as_deref()),
                descending,
                str::cmp,
            ),
            Self::Modality => ordered(Some(a.modalities), Some(b.modalities), descending, Ord::cmp),
            Self::Study => ordered(nonblank(a.title), nonblank(b.title), descending, |a, b| {
                a.to_lowercase().cmp(&b.to_lowercase())
            }),
        }
    }
}

fn nonblank(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

fn ordered<T: ?Sized>(
    a: Option<&T>,
    b: Option<&T>,
    descending: bool,
    compare: impl FnOnce(&T, &T) -> Ordering,
) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            if descending {
                compare(b, a)
            } else {
                compare(a, b)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn natural_compare(a: &str, b: &str) -> Ordering {
    let a = a.to_lowercase();
    let b = b.to_lowercase();
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    while let (Some(&first), Some(&second)) = (x.first(), y.first()) {
        if first.is_ascii_digit() && second.is_ascii_digit() {
            let i = x.iter().take_while(|c| c.is_ascii_digit()).count();
            let j = y.iter().take_while(|c| c.is_ascii_digit()).count();
            let significant = |digits: &[u8]| digits.iter().take_while(|&&c| c == b'0').count();
            let m = &x[significant(&x[..i])..i];
            let n = &y[significant(&y[..j])..j];
            let order = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
            if !order.is_eq() {
                return order;
            }
            x = &x[i..];
            y = &y[j..];
        } else {
            let order = first.cmp(&second);
            if !order.is_eq() {
                return order;
            }
            x = &x[1..];
            y = &y[1..];
        }
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(&b))
}

#[derive(Default)]
struct Filters {
    id: String,
    patient: String,
    area: String,
    modality: String,
    from: String,
    through: String,
    time_from: String,
    time_through: String,
}

impl Filters {
    fn parsed(&self) -> std::result::Result<Query, &'static str> {
        let [from, through] = [
            bound(
                &self.from,
                parse_date,
                tr(
                    "Дата в формате ГГГГ-ММ-ДД или ДД.ММ.ГГГГ",
                    "Use YYYY-MM-DD or DD.MM.YYYY for the date",
                ),
            )?,
            bound(
                &self.through,
                parse_date,
                tr(
                    "Дата в формате ГГГГ-ММ-ДД или ДД.ММ.ГГГГ",
                    "Use YYYY-MM-DD or DD.MM.YYYY for the date",
                ),
            )?,
        ];
        let [time_from, time_through] = [
            bound(
                &self.time_from,
                parse_time,
                tr(
                    "Время в формате ЧЧ:ММ или ЧЧ:ММ:СС",
                    "Use HH:MM or HH:MM:SS for the time",
                ),
            )?,
            bound(
                &self.time_through,
                parse_time,
                tr(
                    "Время в формате ЧЧ:ММ или ЧЧ:ММ:СС",
                    "Use HH:MM or HH:MM:SS for the time",
                ),
            )?
            .map(|mut time| {
                // Include the remainder of the specified hour, minute, or second.
                time.push(char::MAX);
                time
            }),
        ];
        if through
            .as_ref()
            .zip(from.as_ref())
            .is_some_and(|(end, start)| start > end)
            || time_through
                .as_ref()
                .zip(time_from.as_ref())
                .is_some_and(|(end, start)| start > end)
        {
            return Err(tr(
                "Начало периода позже его окончания",
                "The start of the range is after the end",
            ));
        }
        Ok(Query {
            text: [&self.id, &self.patient, &self.area].map(|value| value.trim().to_lowercase()),
            modality: self.modality.clone(),
            dates: [from, through],
            times: [time_from, time_through],
        })
    }
}

fn bound(
    value: &str,
    parse: impl FnOnce(&str) -> Option<String>,
    error: &'static str,
) -> std::result::Result<Option<String>, &'static str> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse(value).map(Some).ok_or(error)
    }
}

struct Query {
    text: [String; 3],
    modality: String,
    dates: [Option<String>; 2],
    times: [Option<String>; 2],
}

impl Query {
    fn includes(&self, uid: &str, entry: &StudyEntry) -> bool {
        let id = entry
            .patient
            .id
            .as_deref()
            .unwrap_or_default()
            .to_lowercase();
        let area = entry.area.to_lowercase();
        (id.contains(&self.text[0])
            || uid.contains(&self.text[0])
            || entry
                .id
                .as_ref()
                .is_some_and(|id| id.to_lowercase().contains(&self.text[0])))
            && (entry.patient_index.contains(&self.text[1])
                || entry
                    .patient
                    .sex_label()
                    .is_some_and(|label| label.to_lowercase().contains(&self.text[1])))
            && area.contains(&self.text[2])
            && (self.modality.is_empty() || entry.modalities.contains(&self.modality))
            && within(
                entry.stamp.as_ref().map(|stamp| stamp.date.as_str()),
                &self.dates,
            )
            && within(
                entry.stamp.as_ref().and_then(|stamp| stamp.time.as_deref()),
                &self.times,
            )
    }
}

fn within(value: Option<&str>, range: &[Option<String>; 2]) -> bool {
    range[0]
        .as_deref()
        .is_none_or(|low| value.is_some_and(|value| value >= low))
        && range[1]
            .as_deref()
            .is_none_or(|high| value.is_some_and(|value| value <= high))
}

#[derive(Default)]
pub struct Catalog {
    pub open: bool,
    pub error: String,
    entries: BTreeMap<String, StudyEntry>,
    filters: Filters,
    table: StudyTable,
    selected: Option<String>,
}

pub(crate) enum StudyAction {
    Open(String),
    Export(String),
}

impl Catalog {
    pub fn forget_cached(&mut self, uid: &str) {
        self.entries.remove(uid);
        if self.selected.as_deref() == Some(uid) {
            self.selected = None;
        }
    }

    pub fn from_folder(index: Vec<IndexedSeries<ObjectLocation>>) -> Self {
        let mut catalog = Self::default();
        let mut studies = BTreeMap::<_, Vec<_>>::new();
        for series in index {
            studies
                .entry(series.key.study.clone())
                .or_default()
                .push(series);
        }
        for (uid, mut series) in studies {
            let source = Source::Folder(Arc::new(
                series
                    .iter_mut()
                    .map(|item| (item.key.clone(), std::mem::take(&mut item.paths)))
                    .collect(),
            ));
            let entry = catalog.entries.entry(uid).or_default();
            for item in series {
                let row = CatalogSeries::from_index(&item, source.clone());
                entry.series.insert(item.key, row);
            }
            entry.update_summary();
        }
        catalog
    }

    pub fn remember_study(&mut self, folder: &Self, uid: &str) {
        if let Some(study) = folder.entries.get(uid) {
            self.entries.insert(uid.to_owned(), study.clone());
        }
    }

    pub fn register_cache(&mut self, study: &Arc<CachedStudy>) {
        let Some(first) = study.series.first() else {
            return;
        };
        let entry = self.entries.entry(first.key.study.clone()).or_default();
        entry.series.extend(study.series.iter().map(|series| {
            (
                series.key.clone(),
                CatalogSeries::from_index(series, Source::Cache(study.clone())),
            )
        }));
        entry.update_summary();
    }
    pub(crate) fn comparison_choices(
        &self,
    ) -> impl Iterator<Item = (&SeriesKey, &CatalogSeries, StudyRow<'_>)> {
        self.entries.values().flat_map(|study| {
            study
                .series
                .iter()
                .map(|(key, series)| (key, series, study.row()))
        })
    }

    pub fn register(&mut self, library: &Library, source: &Source) {
        let mut updated = BTreeSet::new();
        for series in &library.series {
            updated.insert(&series.key.study);
            self.entries
                .entry(series.key.study.clone())
                .or_default()
                .series
                .insert(
                    series.key.clone(),
                    CatalogSeries::new(series, source.clone()),
                );
        }
        for uid in updated {
            self.entries.get_mut(uid).unwrap().update_summary();
        }
    }

    pub fn source(&self, key: &SeriesKey) -> Option<Source> {
        Some(
            self.entries
                .get(&key.study)?
                .series
                .get(key)?
                .source
                .clone(),
        )
    }

    pub fn series_in(&self, uid: &str) -> Vec<(&SeriesKey, &CatalogSeries)> {
        let Some(entry) = self.entries.get(uid) else {
            return Vec::new();
        };
        let mut series: Vec<_> = entry.series.iter().collect();
        series.sort_by_key(|(key, entry)| {
            (
                entry.number.is_none(),
                entry.number,
                Reverse(entry.frames),
                *key,
            )
        });
        series
    }

    pub fn ui(
        &mut self,
        ui: &mut Ui,
        active: Option<&str>,
        busy: bool,
        empty: &str,
    ) -> Option<StudyAction> {
        let modalities = self
            .entries
            .values()
            .flat_map(|row| row.modalities.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 157.0 - 3.0 * ui.spacing().item_spacing.x) / 3.0;
            for (value, hint) in [
                (
                    &mut self.filters.id,
                    tr("ID пациента / исследования", "Patient or study ID"),
                ),
                (
                    &mut self.filters.patient,
                    tr("Имя, дата рождения или пол", "Name, birth date or sex"),
                ),
                (
                    &mut self.filters.area,
                    tr(
                        "Область (HEAD, ABDOMEN, CHEST)",
                        "Region (HEAD, ABDOMEN, CHEST)",
                    ),
                ),
            ] {
                ui.add_sized([width, 29.0], TextEdit::singleline(value).hint_text(hint));
            }
            let modality = &mut self.filters.modality;
            ComboBox::from_id_salt("catalog_modality")
                .width(144.0)
                .selected_text(if modality.is_empty() {
                    tr("Все модальности", "All modalities")
                } else {
                    modality.as_str()
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        modality,
                        String::new(),
                        tr("Все модальности", "All modalities"),
                    );
                    for value in &modalities {
                        ui.selectable_value(modality, (*value).into(), *value);
                    }
                });
        });
        ui.horizontal_wrapped(|ui| {
            for (value, label, hint, width) in [
                (
                    &mut self.filters.from,
                    tr("Дата с", "Date from"),
                    tr("ГГГГ-ММ-ДД", "YYYY-MM-DD"),
                    94.0,
                ),
                (
                    &mut self.filters.through,
                    tr("по", "to"),
                    tr("ГГГГ-ММ-ДД", "YYYY-MM-DD"),
                    94.0,
                ),
                (
                    &mut self.filters.time_from,
                    tr("Время с", "Time from"),
                    tr("ЧЧ:ММ", "HH:MM"),
                    62.0,
                ),
                (
                    &mut self.filters.time_through,
                    tr("по", "to"),
                    tr("ЧЧ:ММ", "HH:MM"),
                    62.0,
                ),
            ] {
                ui.small(label);
                ui.add_sized([width, 25.0], TextEdit::singleline(value).hint_text(hint));
            }
            if ui.button(tr("Сбросить фильтры", "Reset filters")).clicked() {
                self.filters = Filters::default();
            }
        });
        ui.add_space(6.0);
        let query = self.filters.parsed();
        if let Err(error) = &query {
            ui.colored_label(ui.visuals().error_fg_color, *error);
        }
        let mut rows: Vec<_> = self
            .entries
            .iter()
            .filter(|(uid, entry)| query.as_ref().is_ok_and(|query| query.includes(uid, entry)))
            .collect();
        let widths = self.table.header(ui);
        let width = widths.iter().sum();
        rows.sort_by(|(a_key, a), (b_key, b)| {
            self.table
                .compare(a.row(), b.row())
                .then_with(|| a_key.cmp(b_key))
        });
        let height = (ui.ctx().content_rect().height() * 0.47).clamp(225.0, 420.0);
        let mut requested = None;
        if rows.is_empty() {
            ui.allocate_ui(vec2(width, height), |ui| {
                ui.set_min_height(height);
                ui.add_space(18.0);
                ui.label(if self.entries.is_empty() {
                    empty
                } else {
                    tr(
                        "Исследований по заданным фильтрам нет",
                        "No studies match the filters",
                    )
                });
            });
        } else {
            ScrollArea::vertical()
                .id_salt("catalog_studies")
                .auto_shrink([false, false])
                .max_height(height)
                .min_scrolled_height(height)
                .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, indices| {
                    for row in indices {
                        let (uid, entry) = rows[row];
                        let selected = self.selected.as_deref().or(active) == Some(uid.as_str());
                        let study_detail = match &entry.id {
                            Some(id) => localized_format!(
                                "{} сер. · ID {id}",
                                "{} series · ID {id}",
                                entry.series.len()
                            ),
                            None => localized_format!("{} сер.", "{} series", entry.series.len()),
                        };
                        let response =
                            table_row(ui, widths, uid, entry.row(), &study_detail, row, selected);
                        if response.clicked() {
                            self.selected = Some(uid.clone());
                        }
                        if response.double_clicked() && !busy {
                            requested = Some(StudyAction::Open(uid.clone()));
                        }
                    }
                });
        }
        ui.separator();
        if !self.error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.error);
        }
        ui.horizontal(|ui| {
            let selection = self
                .selected
                .as_deref()
                .or(active)
                .filter(|selected| rows.iter().any(|(uid, _)| *uid == *selected));
            if ui
                .add_enabled(
                    !busy && selection.is_some(),
                    Button::new(tr("Открыть исследование", "Open study")),
                )
                .clicked()
            {
                requested = selection.map(|uid| StudyAction::Open(uid.to_owned()));
            }
            if ui
                .add_enabled(
                    !busy && selection.is_some(),
                    Button::new(tr("Экспорт…", "Export…")),
                )
                .clicked()
            {
                requested = selection.map(|uid| StudyAction::Export(uid.to_owned()));
            }
            if busy {
                ui.spinner();
            }
            ui.small(localized_format!(
                "Исследований {} из {}  ·  {} · {}",
                "Studies {} of {}  ·  {} · {}",
                rows.len(),
                self.entries.len(),
                self.table.column.label(),
                if self.table.descending {
                    tr("по убыванию", "descending")
                } else {
                    tr("по возрастанию", "ascending")
                }
            ));
        });
        requested
    }
}

#[derive(Default)]
pub(crate) struct StudyTable {
    column: Column,
    descending: bool,
}

impl StudyTable {
    pub(crate) fn header(&mut self, ui: &mut Ui) -> [f32; 7] {
        self.header_with_title(ui, Column::Study.label())
    }

    pub(crate) fn header_with_title(&mut self, ui: &mut Ui, title: &str) -> [f32; 7] {
        let width = (ui.available_width() - 12.0).max(1.0);
        let widths = [0.108, 0.196, 0.111, 0.105, 0.133, 0.139, 0.208].map(|w| w * width);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.spacing_mut().button_padding.x = 4.0;
            for (column, width) in Column::ALL.into_iter().zip(widths) {
                let label = if column == Column::Study {
                    title
                } else {
                    column.label()
                };
                let response = ui
                    .add_sized(
                        [width, 31.0],
                        Button::new(RichText::new(label).size(12.0))
                            .selected(column == self.column)
                            .truncate(),
                    )
                    .on_hover_text(tr("Изменить порядок сортировки", "Change sort order"));
                if column == self.column {
                    let tip = response.rect.right_center() - vec2(9.0, 0.0);
                    let direction = if self.descending { 1.0 } else { -1.0 };
                    ui.painter().add(Shape::convex_polygon(
                        vec![
                            tip + vec2(0.0, 3.0 * direction),
                            tip + vec2(-3.0, -2.0 * direction),
                            tip + vec2(3.0, -2.0 * direction),
                        ],
                        ui.visuals().text_color(),
                        Stroke::NONE,
                    ));
                }
                if response.clicked() {
                    self.descending = column == self.column && !self.descending;
                    self.column = column;
                }
            }
        });
        widths
    }

    pub(crate) fn compare(&self, a: StudyRow<'_>, b: StudyRow<'_>) -> Ordering {
        self.column.compare(a, b, self.descending)
    }
}

pub(crate) fn table_row(
    ui: &mut Ui,
    widths: [f32; 7],
    uid: &str,
    entry: StudyRow<'_>,
    study_detail: &str,
    row: usize,
    selected: bool,
) -> Response {
    let title = dicom::study_description(entry.title);
    let width = widths.iter().sum();
    let (rect, response) = ui.allocate_exact_size(vec2(width, ROW_HEIGHT), Sense::click());
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            title,
        )
    });
    let painter = ui.painter();
    let visuals = ui.visuals();
    let colors = crate::theme::chrome(ui.ctx());
    let fill = if selected {
        visuals.selection.bg_fill
    } else if response.hovered() {
        visuals.widgets.hovered.bg_fill
    } else if row % 2 == 0 {
        visuals.faint_bg_color
    } else {
        Color32::TRANSPARENT
    };
    painter.rect_filled(rect, colors.rounding, fill);
    if selected {
        painter.vline(
            rect.left() + 1.0,
            rect.shrink(5.0).y_range(),
            visuals.selection.stroke,
        );
    }
    let p = entry.patient;
    let patient_detail = [p.born.as_deref(), p.sex_label()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let date = entry.stamp.map(|stamp| dicom::readable_date(&stamp.date));
    let time = entry.stamp.and_then(Timestamp::readable_time);
    let mut x = rect.left();
    for (column, (width, (value, sub))) in widths
        .into_iter()
        .zip([
            (p.id.as_deref().unwrap_or("—"), ""),
            (p.name.as_deref().unwrap_or("—"), &patient_detail),
            (nonblank(entry.area).unwrap_or("—"), ""),
            (date.as_deref().unwrap_or("—"), ""),
            (time.as_deref().unwrap_or("—"), ""),
            ("", ""),
            (title, study_detail),
        ])
        .enumerate()
    {
        let clip = Rect::from_min_max(
            pos2(x + 6.0, rect.top()),
            pos2(x + width - 4.0, rect.bottom()),
        );
        let p = painter.with_clip_rect(clip);
        if Column::ALL[column] == Column::Modality {
            modality_tags(&p, clip, entry.modalities, colors);
            x += width;
            continue;
        }
        let y = if sub.is_empty() {
            rect.center().y
        } else {
            rect.top() + 14.0
        };
        p.text(
            pos2(x + 6.0, y),
            Align2::LEFT_CENTER,
            value,
            FontId::proportional(13.0),
            if selected {
                colors.selection_text
            } else {
                visuals.text_color()
            },
        );
        if !sub.is_empty() {
            p.text(
                pos2(x + 6.0, rect.top() + 33.0),
                Align2::LEFT_CENTER,
                sub,
                FontId::proportional(11.0),
                if selected {
                    crate::theme::readable_on(colors.text_secondary, fill)
                } else {
                    visuals.weak_text_color()
                },
            );
        }
        x += width;
    }
    let stamp = entry.stamp.map_or("", |stamp| stamp.kind.label());
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_ui(|ui| {
            ui.strong(title);
            ui.label(p.name.as_deref().unwrap_or("—"));
            if !study_detail.is_empty() {
                ui.label(study_detail);
            }
            ui.label(format!("Study Instance UID {uid}"));
            ui.label(format!(
                "{} · {}",
                nonblank(entry.area).unwrap_or("—"),
                entry
                    .modalities
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            if !stamp.is_empty() {
                ui.label(format!(
                    "{} · {} {}",
                    stamp,
                    date.as_deref().unwrap_or("—"),
                    time.as_deref().unwrap_or("—")
                ));
            }
        })
}

fn modality_tags(
    painter: &Painter,
    bounds: Rect,
    values: &BTreeSet<String>,
    colors: crate::theme::Palette,
) {
    let fallback = colors.text;
    let font = FontId::monospace(12.0);
    let mut x = bounds.left();
    for (index, value) in values.iter().enumerate() {
        let tone = match value.as_str() {
            "CT" => colors.accent,
            "DX" | "CR" | "MG" => colors.warning,
            "MR" => colors.info,
            "US" => colors.success,
            "PT" | "NM" => colors.error,
            _ => fallback,
        };
        let tone = crate::theme::readable_on(tone, colors.surface_alt);
        let text = painter.layout_no_wrap(value.clone(), font.clone(), tone);
        let width = text.size().x + 13.0;
        let remaining = values.len() - index - 1;
        let overflow_width = if remaining > 0 { 25.0 } else { 0.0 };
        if x + width + overflow_width > bounds.right() && index != 0 {
            painter.text(
                pos2(x, bounds.center().y),
                Align2::LEFT_CENTER,
                format!("+{}", remaining + 1),
                font,
                fallback,
            );
            break;
        }
        let tag = Rect::from_min_size(pos2(x, bounds.center().y - 12.0), vec2(width, 24.0));
        painter.rect_filled(tag, colors.rounding, colors.surface_alt);
        painter.text(
            tag.center(),
            Align2::CENTER_CENTER,
            value,
            font.clone(),
            tone,
        );
        x += width + 4.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_patient_ids_numerically_and_keeps_missing_values_last() {
        assert!(natural_compare("P-2", "P-10").is_lt());
        assert!(natural_compare("2", "0010").is_lt());
        assert!(ordered::<str>(None, Some("5"), true, natural_compare).is_gt());
    }

    #[test]
    fn includes_whole_end_minute_in_time_filter() {
        let filters = Filters {
            from: "20.11.2026".into(),
            through: "2026-11-20".into(),
            time_from: "14:30".into(),
            time_through: "14:31".into(),
            ..Filters::default()
        };
        let query = filters.parsed().unwrap();
        assert!(within(Some("143159.999"), &query.times));
        assert!(!within(Some("143200"), &query.times));
        assert!(!within(None, &query.dates));
    }

    #[test]
    fn groups_imports_by_study_uid_and_keeps_each_series_source() {
        let make_series = |study: &str, uid: &str, title: &str, modality: &str, number| {
            Arc::new(Series {
                incomplete: false,
                title: title.into(),
                study: "Study description".into(),
                study_id: Some("LOC-42".into()),
                number: Some(number),
                key: SeriesKey {
                    study: study.into(),
                    series: uid.into(),
                },
                frame_of_reference: None,
                anatomy: "HEAD".into(),
                recorded: Timestamp::acquisition("20261120020306.368"),
                patient: PatientInfo {
                    id: Some("108".into()),
                    ..PatientInfo::default()
                },
                modality: modality.into(),
                frames: Vec::new(),
                window: crate::volume::Window::linear(40.0, 400.0),
                fill: 0.0,
                value_magnitude: 0.0,
                frame_ms: 100.0,
            })
        };
        let head = make_series("1.2.3", "1.2.3.2", "Head", "CT", 1);
        let bone = make_series("1.2.3", "1.2.3.1", "Bone", "CT", 2);
        let mr = make_series("1.2.3", "1.2.3.3", "Brain", "MR", 3);
        let second_study = make_series("1.2.4", "1.2.4.1", "Head", "CT", 1);
        let first: Arc<[PathBuf]> = vec!["first.zip".into()].into();
        let second: Arc<[PathBuf]> = vec!["second.zip".into()].into();
        let mut catalog = Catalog::default();
        let mut library = Library::default();
        library.series = vec![head.clone(), second_study];
        catalog.register(&library, &Source::Local(first.clone()));
        library.series = vec![mr.clone(), bone, mr.clone()];
        catalog.register(&library, &Source::Local(second.clone()));
        assert_eq!(catalog.entries.len(), 2);
        let study = &catalog.entries["1.2.3"];
        assert_eq!(study.series.len(), 3);
        assert_eq!(study.modalities, BTreeSet::from(["CT".into(), "MR".into()]));
        assert_eq!(
            catalog
                .series_in("1.2.3")
                .iter()
                .map(|(_, item)| item.title.as_str())
                .collect::<Vec<_>>(),
            ["Head", "Bone", "Brain"]
        );
        assert!(
            matches!(catalog.source(&head.key), Some(Source::Local(paths)) if Arc::ptr_eq(&paths, &first))
        );
        assert!(
            matches!(catalog.source(&mr.key), Some(Source::Local(paths)) if Arc::ptr_eq(&paths, &second))
        );
        let filters = Filters {
            id: "loc-42".into(),
            modality: "MR".into(),
            ..Filters::default()
        };
        let query = filters.parsed().unwrap();
        assert!(query.includes("1.2.3", study));
        assert!(!query.includes("1.2.4", &catalog.entries["1.2.4"]));
    }
}
