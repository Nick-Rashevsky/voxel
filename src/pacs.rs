use crate::dicom::{self, IndexedSeries, Library, PatientInfo, patient_name, readable_date};
use crate::dimse;
use crate::i18n::{config_directory, localized_format, tr};
use crate::pacs_log::{PacsLog, Trace};
use crate::pacs_progress::{DownloadProgress, TransferWriter};
use crate::study::{SeriesKey, Timestamp, TimestampKind};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Days, Local, Months, NaiveDate};
use memchr::memmem;
use reqwest::{
    StatusCode, Url,
    blocking::{Client, Response},
    header::{ACCEPT, CONTENT_TYPE},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transport {
    #[default]
    Dimse,
    Web,
}

impl Transport {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dimse => "DICOM DIMSE",
            Self::Web => "DICOMweb",
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub transport: Transport,
    pub name: String,
    pub dimse: dimse::Settings,
    pub url: String,
    #[serde(skip)]
    pub token: String,
}

fn profile_file() -> Result<PathBuf> {
    config_directory()
        .map(|directory| directory.join("pacs-profiles.json"))
        .context(tr(
            "Папка настроек недоступна",
            "Configuration directory unavailable",
        ))
}

pub fn load_profiles() -> Result<Vec<Connection>> {
    let file = match File::open(profile_file()?) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(serde_json::from_reader(BufReader::new(file))?)
}

pub fn save_profiles(profiles: &[Connection]) -> Result<()> {
    let path = profile_file()?;
    let directory = path.parent().context("Invalid PACS profile path")?;
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(file.as_file_mut(), profiles)?;
    file.as_file().sync_all()?;
    file.persist(&path)?;
    Ok(())
}

#[derive(Clone)]
pub struct RemoteStudy {
    pub uid: String,
    pub title: String,
    pub area: String,
    pub stamp: Option<Timestamp>,
    pub modalities: BTreeSet<String>,
    pub series_count: Option<String>,
    pub instances: Option<String>,
    pub study_id: Option<String>,
    pub patient: PatientInfo,
}

#[derive(Clone)]
pub struct RemoteSeries {
    pub uid: String,
    pub title: String,
    pub modality: String,
    pub count: Option<u64>,
}

pub struct CachedStudy {
    directory: std::sync::Arc<tempfile::TempDir>,
    pub series: Vec<IndexedSeries>,
    pub raw_paths: Vec<PathBuf>,
    pub study_uid: String,
    pub requested_series: Option<String>,
    pub expected: Option<u64>,
    pub series_expected: BTreeMap<String, u64>,
    pub complete: bool,
}

impl CachedStudy {
    pub(crate) fn from_files(
        directory: tempfile::TempDir,
        paths: Vec<PathBuf>,
        study: &str,
    ) -> Result<Self> {
        let mut series = dicom::index_study(paths.clone(), study)?;
        ensure!(
            !series.is_empty(),
            "{}",
            tr(
                "В загруженном исследовании нет поддерживаемых серий",
                "The downloaded study has no supported image series",
            )
        );
        series.sort_by_key(|series| {
            (
                series.number.is_none(),
                series.number,
                std::cmp::Reverse(series.frames),
            )
        });
        Ok(Self {
            directory: std::sync::Arc::new(directory),
            series,
            raw_paths: paths,
            study_uid: study.to_owned(),
            requested_series: None,
            expected: None,
            series_expected: BTreeMap::new(),
            complete: true,
        })
    }

    pub fn load(&self, key: Option<&SeriesKey>) -> Result<Library> {
        if let Some(key) = key {
            let entry = self
                .series
                .iter()
                .find(|series| &series.key == key)
                .context(tr(
                    "Серия отсутствует в кэше",
                    "Series is unavailable in the cache",
                ))?;
            return dicom::import_cached(entry, &self.directory);
        }
        let mut last_error = None;
        for entry in &self.series {
            match dicom::import_cached(entry, &self.directory) {
                Ok(library) => return Ok(library),
                Err(error) => {
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            anyhow::anyhow!("{}", tr("Нет поддерживаемых серий", "No supported series"))
        }))
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct Search {
    pub field: Field,
    pub term: String,
    pub modality: String,
    pub from: String,
    pub through: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum DatePreset {
    #[default]
    Today,
    Yesterday,
    Week,
    Month,
    All,
    Custom,
}

impl DatePreset {
    pub const QUICK: [Self; 5] = [
        Self::Today,
        Self::Yesterday,
        Self::Week,
        Self::Month,
        Self::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Today => tr("Сегодня", "Today"),
            Self::Yesterday => tr("Вчера", "Yesterday"),
            Self::Week => tr("За последнюю неделю", "Last week"),
            Self::Month => tr("За последний месяц", "Last month"),
            Self::All => tr("Все даты", "All dates"),
            Self::Custom => tr("Свой период", "Custom range"),
        }
    }

    fn bounds(self, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
        match self {
            Self::Today => Some((today, today)),
            Self::Yesterday => today.pred_opt().map(|date| (date, date)),
            Self::Week => today
                .checked_sub_days(Days::new(6))
                .map(|date| (date, today)),
            Self::Month => today
                .checked_sub_months(Months::new(1))
                .map(|date| (date, today)),
            Self::All | Self::Custom => None,
        }
    }
}

impl Search {
    pub fn apply_date_preset(&mut self, preset: DatePreset) {
        if let Some((from, through)) = preset.bounds(Local::now().date_naive()) {
            self.from = from.format("%Y-%m-%d").to_string();
            self.through = through.format("%Y-%m-%d").to_string();
        } else if preset == DatePreset::All {
            self.from.clear();
            self.through.clear();
        }
    }

    pub fn default_date_preset(&self) -> DatePreset {
        if self.term.trim().is_empty() {
            DatePreset::Today
        } else {
            DatePreset::All
        }
    }

    pub fn date_query(&self) -> Result<String> {
        let from = date_input(&self.from)?;
        let through = date_input(&self.through)?;
        ensure!(
            from.is_empty() || through.is_empty() || from <= through,
            "{}",
            tr(
                "Начало периода позже конца",
                "The start of the range is after the end"
            )
        );
        Ok(if from == through {
            from
        } else {
            format!("{from}-{through}")
        })
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Field {
    #[default]
    Patient,
    PatientId,
    Accession,
}

impl Field {
    pub const ALL: [Self; 3] = [Self::Patient, Self::PatientId, Self::Accession];
    pub fn label(self) -> &'static str {
        match self {
            Self::Patient => tr("Имя пациента", "Patient name"),
            Self::PatientId => tr("ID пациента", "Patient ID"),
            Self::Accession => tr("Номер направления", "Accession number"),
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Self::Patient => "PatientName",
            Self::PatientId => "PatientID",
            Self::Accession => "AccessionNumber",
        }
    }
}

/// Compare DICOM person names by representation, treating component separators as spaces.
pub(crate) struct PatientNameQuery(String);

impl PatientNameQuery {
    fn new(search: &Search) -> Option<Self> {
        let term = search.term.trim();
        if search.field != Field::Patient || term.contains(['*', '?']) {
            return None;
        }
        let name = Self::fold(term);
        (!name.is_empty()).then_some(Self(name))
    }

    fn fold(name: &str) -> String {
        name.split(|ch: char| ch.is_whitespace() || ch == '^')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    }

    pub(crate) fn matches(&self, name: &str) -> bool {
        name.split('=')
            .any(|representation| Self::fold(representation).contains(&self.0))
    }
}

fn lookup_studies(
    search: &Search,
    trace: &Trace<'_>,
    mut query: impl FnMut(&Search, Option<&PatientNameQuery>) -> Result<Vec<RemoteStudy>>,
) -> Result<Vec<RemoteStudy>> {
    let Some(name) = PatientNameQuery::new(search) else {
        return query(search, None);
    };
    let mut request = search.clone();
    let token = name.0.split_whitespace().next().unwrap();
    request.term = format!("*{}*", token.to_uppercase());
    let initial = query(&request, Some(&name))?;
    if !initial.is_empty() {
        return Ok(initial);
    }
    // PN case handling depends on the SCP. Fetch metadata only, keeping every
    // other filter, and compare the name locally if the narrower query misses.
    trace.event("patient_name_metadata_fallback", format_args!(""));
    request.term.clear();
    query(&request, Some(&name))
}

fn date_input(text: &str) -> Result<String> {
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    crate::study::parse_date(text).context(tr(
        "Укажите корректную дату в формате ГГГГ-ММ-ДД",
        "Enter a valid date in YYYY-MM-DD format",
    ))
}

struct Session<'a> {
    client: Client,
    base: Url,
    token: &'a str,
}

impl Connection {
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() && self.transport == Transport::Dimse {
            self.dimse.server_ae.trim()
        } else {
            self.name.trim()
        }
    }

    pub fn endpoint(&self) -> String {
        match self.transport {
            Transport::Dimse => {
                let ip = self.dimse.ip.trim();
                let port = self.dimse.server_port.trim();
                let address = if ip.contains(':') {
                    format!("[{ip}]:{port}")
                } else {
                    format!("{ip}:{port}")
                };
                format!(
                    "{} @ {address} · {}",
                    self.dimse.server_ae.trim(),
                    self.dimse.retrieval.label()
                )
            }
            Transport::Web => self.url.trim().into(),
        }
    }

    fn session(&self) -> Result<Session<'_>> {
        let base = Url::parse(self.url.trim()).context(tr(
            "Введите полный URL сервиса DICOMweb",
            "Enter the full URL of the DICOMweb service",
        ))?;
        ensure!(
            matches!(base.scheme(), "https" | "http")
                && base.host().is_some()
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "{}",
            tr(
                "URL должен содержать схему и адрес DICOMweb",
                "The URL must contain a scheme and a DICOMweb address"
            )
        );
        let token = self.token.trim();
        ensure!(
            token.is_empty() || base.scheme() == "https",
            "{}",
            tr(
                "Для Bearer-токена требуется HTTPS",
                "Bearer tokens require HTTPS"
            )
        );
        let builder = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(None);
        let loopback = match base.host() {
            Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        };
        let client = if loopback {
            builder.no_proxy()
        } else {
            builder
        }
        .build()?;
        Ok(Session {
            client,
            base,
            token,
        })
    }

    fn web_session(&self) -> Result<Session<'_>> {
        ensure!(
            !self.name.trim().is_empty(),
            "{}",
            tr("Укажите имя сервера", "Enter a server name")
        );
        self.session()
    }

    pub fn verify(&self, log: &PacsLog) -> Result<()> {
        match self.transport {
            Transport::Dimse => log.run("C-ECHO", |trace| self.dimse.verify(trace)),
            Transport::Web => log.run("QIDO-RS-VERIFY", |trace| {
                let session = trace.check("web_session", self.web_session())?;
                let mut url = session.url(&["studies"])?;
                url.query_pairs_mut().append_pair("limit", "1");
                session.json(url, trace)?;
                Ok(())
            }),
        }
    }

    pub fn studies(&self, search: &Search, log: &PacsLog) -> Result<Vec<RemoteStudy>> {
        match self.transport {
            Transport::Dimse => log.run("C-FIND", |trace| {
                lookup_studies(search, trace, |request, name| {
                    self.dimse.studies(request, name, trace)
                })
            }),
            Transport::Web => log.run("QIDO-RS", |trace| {
                lookup_studies(search, trace, |request, name| {
                    self.web_studies(request, name, trace)
                })
            }),
        }
    }

    fn web_studies(
        &self,
        search: &Search,
        name: Option<&PatientNameQuery>,
        trace: &Trace<'_>,
    ) -> Result<Vec<RemoteStudy>> {
        let session = trace.check("web_session", self.web_session())?;
        let mut url = session.url(&["studies"])?;
        let date = trace.check("build_query", search.date_query())?;
        let mut query = url.query_pairs_mut();
        for tag in [
            "00080020", "00080030", "00080061", "00080063", "00081030", "00100010", "00100020",
            "00100030", "00100040", "00200010", "00201206", "00201208",
        ] {
            query.append_pair("includefield", tag);
        }
        if !search.term.trim().is_empty() {
            query.append_pair(search.field.tag(), search.term.trim());
        }
        if !search.modality.is_empty() {
            query.append_pair("ModalitiesInStudy", &search.modality);
        }
        if !date.is_empty() {
            query.append_pair("StudyDate", &date);
        }
        drop(query);
        let mut studies = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut offset = 0;
        loop {
            let mut page = url.clone();
            page.query_pairs_mut()
                .append_pair("limit", "200")
                .append_pair("offset", &offset.to_string());
            let entries = session.json(page, trace)?;
            if entries.is_empty() {
                break;
            }
            let before = seen.len();
            for entry in &entries {
                let Some(study) = web_study(entry) else {
                    continue;
                };
                if seen.insert(study.uid.clone())
                    && name
                        .is_none_or(|filter| web_patient_names(entry).any(|pn| filter.matches(pn)))
                {
                    studies.push(study);
                }
            }
            if seen.len() == before {
                trace.event("study_page_no_progress", format_args!("offset={offset}"));
                break;
            }
            offset += entries.len();
        }
        trace.event("study_results", format_args!("count={}", studies.len()));
        Ok(studies)
    }

    pub fn series(&self, study: &str, log: &PacsLog) -> Result<Vec<RemoteSeries>> {
        ensure!(valid_uid(study), "Invalid study UID");
        log.run("PACS-SERIES", |trace| match self.transport {
            Transport::Dimse => self.dimse.series(study, trace),
            Transport::Web => {
                let session = self.web_session()?;
                self.web_series(&session, study, trace)
            }
        })
    }

    fn web_series(
        &self,
        session: &Session<'_>,
        study: &str,
        trace: &Trace<'_>,
    ) -> Result<Vec<RemoteSeries>> {
        let mut offset = 0;
        let mut found = BTreeMap::new();
        loop {
            let mut url = session.url(&["studies", study, "series"])?;
            url.query_pairs_mut()
                .append_pair("limit", "100")
                .append_pair("offset", &offset.to_string());
            let rows = session.json(url, trace)?;
            let previous = found.len();
            for row in &rows {
                if let Some(uid) = uid(row, "0020000E") {
                    found.insert(
                        uid.clone(),
                        RemoteSeries {
                            uid,
                            title: first(row, "0008103E").unwrap_or_default(),
                            modality: first(row, "00080060").unwrap_or_default(),
                            count: first(row, "00201209").and_then(|value| value.parse().ok()),
                        },
                    );
                }
            }
            if rows.is_empty() || found.len() == previous {
                break;
            }
            offset += rows.len();
        }
        Ok(found.into_values().collect())
    }

    pub fn cache_study(
        &self,
        study: &str,
        series: Option<&str>,
        expected: Option<u64>,
        allow_partial: bool,
        session_cache: &Path,
        log: &PacsLog,
        progress: &DownloadProgress,
    ) -> Result<CachedStudy> {
        let operation = match self.transport {
            Transport::Dimse => self.dimse.retrieval.label(),
            Transport::Web => "WADO-RS",
        };
        log.run(operation, |trace| {
            let directory = trace
                .check(
                    "create_study_cache",
                    tempfile::Builder::new()
                        .prefix("voxel-pacs-")
                        .tempdir_in(session_cache),
                )
                .context(tr(
                    "Не удалось создать временный кэш PACS",
                    "Could not create the temporary PACS cache",
                ))?;
            let (paths, complete, series_expected) = match self.transport {
                Transport::Dimse => {
                    let (paths, complete) = self.dimse.retrieve(
                        study,
                        series,
                        allow_partial,
                        directory.path(),
                        trace,
                        progress,
                    )?;
                    (paths, complete, BTreeMap::new())
                }
                Transport::Web => {
                    self.web_retrieve(study, series, directory.path(), trace, progress)?
                }
            };
            if !complete {
                ensure!(
                    allow_partial,
                    "{}",
                    tr(
                        "PACS вернул только часть исследования",
                        "PACS returned only part of the study"
                    )
                );
                trace.event(
                    "partial_retrieval",
                    format_args!("received_objects={}", paths.len()),
                );
            }
            progress.finish();
            trace.event(
                "retrieve_complete",
                format_args!("received_objects={}", paths.len()),
            );
            let mut cached = trace.check(
                "index_cached_study",
                CachedStudy::from_files(directory, paths, study),
            )?;
            ensure!(
                series.is_none_or(|uid| cached.series.iter().all(|entry| entry.key.series == uid)),
                "PACS returned a different series"
            );
            cached.requested_series = series.map(str::to_owned);
            cached.expected = expected;
            cached.series_expected = series_expected;
            cached.complete =
                complete && expected.is_none_or(|count| cached.raw_paths.len() as u64 >= count);
            trace.event(
                "cache_ready",
                format_args!("series={}", cached.series.len()),
            );
            Ok(cached)
        })
    }

    fn web_retrieve(
        &self,
        study: &str,
        requested: Option<&str>,
        directory: &Path,
        trace: &Trace<'_>,
        progress: &DownloadProgress,
    ) -> Result<(Vec<PathBuf>, bool, BTreeMap<String, u64>)> {
        const ACCEPT_DICOM: &str =
            "multipart/related; type=\"application/dicom\"; transfer-syntax=*, application/dicom";
        let session = trace.check("web_session", self.web_session())?;
        let mut paths = Vec::new();
        let mut part = || {
            let path = directory.join(format!("{:06}.dcm", paths.len()));
            let file = File::create_new(&path).context(tr(
                "Не удалось записать объект в кэш",
                "Could not write an instance to the cache",
            ))?;
            paths.push(path);
            Ok(TransferWriter::part_writer(BufWriter::new(file), progress))
        };
        let mut complete = true;
        let mut counts = BTreeMap::new();
        let url = if let Some(series) = requested {
            ensure!(valid_uid(series), "Invalid series UID");
            session.url(&["studies", study, "series", series])?
        } else {
            session.url(&["studies", study])?
        };
        let response = session.send(url, ACCEPT_DICOM, trace)?;
        if requested.is_none()
            && matches!(
                response.status(),
                StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_IMPLEMENTED
            )
        {
            drop(response);
            trace.event("wado_series_fallback", format_args!(""));
            for series in self.web_series(&session, study, trace)? {
                if let Some(count) = series.count {
                    counts.insert(series.uid.clone(), count);
                }
                let response = session.get(
                    session.url(&["studies", study, "series", &series.uid])?,
                    ACCEPT_DICOM,
                    trace,
                )?;
                complete &= response.status() != StatusCode::PARTIAL_CONTENT;
                trace.check("cache_http_response", cache_response(response, &mut part))?;
            }
        } else {
            complete &= response.status() != StatusCode::PARTIAL_CONTENT;
            trace.check(
                "cache_http_response",
                cache_response(require_success(response)?, &mut part),
            )?;
        }
        Ok((paths, complete, counts))
    }
}

fn cache_response<W: Write>(
    response: Response,
    mut new_part: impl FnMut() -> Result<W>,
) -> Result<()> {
    let media: mime::Mime = response
        .headers()
        .get(CONTENT_TYPE)
        .context(tr(
            "В ответе отсутствует Content-Type",
            "The response has no Content-Type header",
        ))?
        .to_str()?
        .parse()
        .context(tr("Некорректный Content-Type", "Invalid Content-Type"))?;
    match media.essence_str() {
        "application/dicom" => {
            let mut out = new_part()?;
            io::copy(&mut BufReader::new(response), &mut out)?;
            out.flush()?;
        }
        "multipart/related" => {
            let boundary = media.get_param("boundary").context(tr(
                "PACS не вернул границу multipart",
                "PACS did not return a multipart boundary",
            ))?;
            let boundary = boundary.as_str();
            ensure!(
                !boundary.is_empty() && boundary.len() <= 70 && !boundary.contains(['\r', '\n']),
                "{}",
                tr(
                    "Некорректная граница multipart",
                    "Invalid multipart boundary"
                )
            );
            copy_parts(response, boundary, new_part)?;
        }
        _ => bail!(
            "{}",
            tr(
                "PACS вернул неподдерживаемый формат исследования",
                "PACS returned an unsupported study format",
            )
        ),
    }
    Ok(())
}

impl Session<'_> {
    fn url(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("{}", tr("Некорректный URL", "Invalid URL")))?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    fn send(&self, url: Url, accept: &str, trace: &Trace<'_>) -> Result<Response> {
        let mut request = self.client.get(url).header(ACCEPT, accept);
        if accept.starts_with("application/dicom+json") {
            request = request.timeout(Duration::from_secs(30));
        }
        if !self.token.is_empty() {
            request = request.bearer_auth(self.token);
        }
        let response = trace
            .check(
                "http_request",
                request.send().map_err(reqwest::Error::without_url),
            )
            .context(tr("Ошибка запроса к PACS", "PACS request failed"))?;
        trace.event(
            "http_response",
            format_args!("status={}", response.status().as_u16()),
        );
        Ok(response)
    }

    fn get(&self, url: Url, accept: &str, trace: &Trace<'_>) -> Result<Response> {
        require_success(self.send(url, accept, trace)?)
    }

    fn json(&self, url: Url, trace: &Trace<'_>) -> Result<Vec<Value>> {
        let response = self.get(url, "application/dicom+json, application/json", trace)?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(Vec::new());
        }
        let bytes = trace.check(
            "read_json_response",
            read_limited(response, 16 * 1024 * 1024),
        )?;
        trace
            .check("decode_json_response", serde_json::from_slice(&bytes))
            .context(tr(
                "Не удалось прочитать ответ DICOM JSON",
                "Could not read the DICOM JSON response",
            ))
    }
}

fn require_success(response: Response) -> Result<Response> {
    ensure!(
        response.status().is_success(),
        "{}",
        localized_format!(
            "PACS ответил HTTP {}",
            "PACS returned HTTP {}",
            response.status().as_u16(),
        )
    );
    Ok(response)
}

fn web_patient_names(row: &Value) -> impl Iterator<Item = &str> {
    values(row, "00100010").flat_map(|value| {
        value.as_str().into_iter().chain(
            ["Alphabetic", "Ideographic", "Phonetic"]
                .into_iter()
                .filter_map(move |tag| value.get(tag).and_then(Value::as_str)),
        )
    })
}

fn web_study(row: &Value) -> Option<RemoteStudy> {
    let name = web_patient_names(row).find_map(patient_name);
    let area = values(row, "00080063")
        .filter_map(|code| first(code, "00080104"))
        .filter(|value| !value.is_empty())
        .collect::<BTreeSet<_>>();
    Some(RemoteStudy {
        uid: uid(row, "0020000D")?,
        title: first(row, "00081030").unwrap_or_default(),
        area: if area.is_empty() {
            first(row, "00180015").unwrap_or_default()
        } else {
            area.into_iter().collect::<Vec<_>>().join(", ")
        },
        stamp: first(row, "00080020").and_then(|date| {
            Timestamp::new(
                &date,
                first(row, "00080030").as_deref(),
                TimestampKind::Study,
            )
        }),
        patient: PatientInfo {
            name,
            id: first(row, "00100020"),
            born: first(row, "00100030").map(|date| readable_date(&date)),
            sex: first(row, "00100040"),
            ..PatientInfo::default()
        },
        instances: first(row, "00201208"),
        series_count: first(row, "00201206"),
        study_id: first(row, "00200010"),
        modalities: values(row, "00080061")
            .filter_map(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect(),
    })
}

fn values<'a>(entry: &'a Value, tag: &str) -> impl Iterator<Item = &'a Value> {
    entry
        .get(tag)
        .and_then(|v| v.get("Value"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn first(entry: &Value, tag: &str) -> Option<String> {
    let value = values(entry, tag).next()?;
    if let Some(text) = value.as_str() {
        Some(text.into())
    } else {
        value.as_u64().map(|n| n.to_string())
    }
}

pub(crate) fn valid_uid(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()))
}

fn uid(entry: &Value, tag: &str) -> Option<String> {
    let text = first(entry, tag)?;
    valid_uid(&text).then_some(text)
}

fn read_limited(response: Response, max: u64) -> Result<Vec<u8>> {
    ensure!(
        response.content_length().is_none_or(|length| length <= max),
        "{}",
        tr(
            "Ответ PACS превышает лимит размера",
            "The PACS response exceeds the size limit"
        )
    );
    let mut bytes = Vec::new();
    response.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= max,
        "{}",
        tr(
            "Ответ PACS превышает лимит размера",
            "The PACS response exceeds the size limit"
        )
    );
    Ok(bytes)
}

fn copy_parts<W: Write>(
    reader: impl Read,
    boundary: &str,
    mut new_part: impl FnMut() -> Result<W>,
) -> Result<()> {
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let marker = format!("--{boundary}");
    let delimiter = format!("\r\n{marker}");
    let finder = memmem::Finder::new(delimiter.as_bytes());
    let mut line = Vec::new();
    let read_line = |reader: &mut BufReader<_>, line: &mut Vec<u8>| -> Result<usize> {
        line.clear();
        let count = reader.take(16_385).read_until(b'\n', line)?;
        ensure!(
            count <= 16_384,
            "{}",
            tr(
                "Слишком длинный заголовок multipart",
                "The multipart header is too long"
            )
        );
        Ok(count)
    };
    let mut preamble = 0;
    loop {
        preamble += read_line(&mut reader, &mut line)?;
        ensure!(
            preamble <= 64 * 1024 && !line.is_empty(),
            "{}",
            tr(
                "Граница multipart не найдена",
                "The multipart boundary was not found"
            )
        );
        if line.strip_suffix(b"\r\n").is_some_and(|value| {
            value
                .strip_prefix(marker.as_bytes())
                .is_some_and(|tail| tail.iter().all(|c| matches!(c, b' ' | b'\t')))
        }) {
            break;
        }
    }
    let mut chunk = vec![0_u8; 64 * 1024];
    let mut buffer = Vec::new();
    let mut eof = false;
    let mut next_chunk = |buffer: &mut Vec<u8>| -> Result<bool> {
        let read = reader.read(&mut chunk)?;
        buffer.extend_from_slice(&chunk[..read]);
        Ok(read != 0)
    };
    loop {
        let header_end = loop {
            if buffer.starts_with(b"\r\n") {
                break 2;
            }
            if let Some(end) = memmem::find(&buffer[..buffer.len().min(16_384)], b"\r\n\r\n") {
                break end + 4;
            }
            ensure!(
                buffer.len() < 16_384 && !eof,
                "{}",
                tr(
                    "Граница заголовка части multipart не найдена",
                    "The multipart part header boundary was not found"
                )
            );
            eof = !next_chunk(&mut buffer)?;
        };
        buffer.drain(..header_end);
        let mut output = new_part()?;
        let mut scan = 0;
        loop {
            if let Some(offset) = finder.find(&buffer[scan..]).map(|offset| scan + offset) {
                let end = offset + delimiter.len();
                let tail = &buffer[end..];
                let closing = tail.starts_with(b"--");
                let suffix = if closing { &tail[2..] } else { tail };
                let spaces = suffix
                    .iter()
                    .take_while(|&&ch| matches!(ch, b' ' | b'\t'))
                    .count();
                let suffix = &suffix[spaces..];
                if suffix.starts_with(b"\r\n") || (closing && suffix.is_empty() && eof) {
                    output.write_all(&buffer[..offset])?;
                    output.flush()?;
                    if closing {
                        return Ok(());
                    }
                    buffer.drain(..end + spaces + 2);
                    break;
                }
                if !eof
                    && spaces < 256
                    && (suffix.is_empty() || suffix == b"\r" || (!closing && suffix == b"-"))
                {
                    output.write_all(&buffer[..offset])?;
                    buffer.drain(..offset);
                    scan = 0;
                } else {
                    scan = end;
                    continue;
                }
            } else {
                let safe = buffer.len().saturating_sub(delimiter.len() - 1);
                output.write_all(&buffer[..safe])?;
                buffer.drain(..safe);
                scan = 0;
            }
            ensure!(
                !eof,
                "{}",
                tr(
                    "Исследование получено не полностью",
                    "The study response is incomplete"
                )
            );
            eof = !next_chunk(&mut buffer)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_study_opens_a_second_series_with_a_wide_dicom_image() {
        use dicom_core::{DataElement, PrimitiveValue, Tag, VR};

        let dir = tempfile::tempdir().unwrap();
        let normal = dicom::tests::ct(301, 0.0, 1, "1.2.3.50");
        let mut wide = dicom::tests::ct(302, 0.0, 1, "1.2.3.50");
        wide.put_str(Tag(0x0020, 0x000e), VR::UI, "1.2.3.4.5.7");
        wide.put(DataElement::new(
            Tag(0x0028, 0x0011),
            VR::US,
            PrimitiveValue::from(9000_u16),
        ));
        wide.put(DataElement::new(
            Tag(0x7fe0, 0x0010),
            VR::OW,
            PrimitiveValue::U16(vec![42; 9000 * 2].into()),
        ));
        let normal_path = dir.path().join("first.dcm");
        let wide_path = dir.path().join("second.dcm");
        normal.write_to_file(&normal_path).unwrap();
        wide.write_to_file(&wide_path).unwrap();
        let cache =
            CachedStudy::from_files(dir, vec![normal_path, wide_path], "1.2.3.4.5").unwrap();
        assert_eq!(cache.series.len(), 2);
        let first = cache.load(Some(&cache.series[0].key)).unwrap();
        assert_eq!(first.series[0].frames[0].dimensions, [2, 2]);
        let second = cache.load(Some(&cache.series[1].key)).unwrap();
        let frame = &second.series[0].frames[0];
        assert_eq!(frame.dimensions, [9000, 2]);
        assert_eq!(frame.hu_at(8999, 1), Some(42.0 * 2.5 - 1024.0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cached_enhanced_series_reads_the_last_frame_without_allocating_the_volume() {
        use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
        use std::io::{Seek, SeekFrom};

        let dir = tempfile::tempdir().unwrap();
        let mut object = dicom::tests::ct(303, 0.0, 1, "1.2.3.50");
        for tag in [Tag(0x28, 0x10), Tag(0x28, 0x11)] {
            object.put(DataElement::new(tag, VR::US, PrimitiveValue::from(512_u16)));
        }
        object.put_str(Tag(0x28, 8), VR::IS, "1600");
        let mut prefix = Vec::new();
        object.write_all(&mut prefix).unwrap();
        // The small synthetic Pixel Data is last. Declare a full native value
        // and make it sparse so the test doesn't need an 800 MiB fixture.
        let pixel_offset = prefix.len() - 8;
        assert_eq!(
            &prefix[pixel_offset - 12..pixel_offset - 8],
            &[0xe0, 0x7f, 0x10, 0x00]
        );
        let frame_bytes = 512 * 512 * 2;
        let pixel_bytes: u32 = 1600 * frame_bytes;
        prefix[pixel_offset - 4..pixel_offset].copy_from_slice(&pixel_bytes.to_le_bytes());
        let path = dir.path().join("large.dcm");
        let mut file = File::create(&path).unwrap();
        file.write_all(&prefix).unwrap();
        file.set_len(pixel_offset as u64 + u64::from(pixel_bytes))
            .unwrap();
        file.seek(SeekFrom::Start(
            pixel_offset as u64 + u64::from(1599 * frame_bytes),
        ))
        .unwrap();
        file.write_all(&100_u16.to_le_bytes()).unwrap();
        drop(file);

        let mut cache = CachedStudy::from_files(dir, vec![path.clone()], "1.2.3.4.5").unwrap();
        cache.series[0].decoded_bytes = usize::MAX;
        let library = cache.load(Some(&cache.series[0].key)).unwrap();
        drop(cache);
        let series = &library.series[0];
        assert_eq!(series.frames.len(), 1600);
        assert!(series.frames.iter().all(dicom::Frame::deferred));
        let last = series.frames[1599].materialize().unwrap();
        assert_eq!(last.hu_at(0, 0), Some(-774.0));
        assert_eq!(last.hu_at(1, 0), Some(-1024.0));
        assert!(series.volume().is_err());
        drop(library);
        assert!(
            !path.exists(),
            "the PACS files should be freed after the last series is dropped"
        );
    }

    #[test]
    fn patient_lookup_falls_back_to_case_insensitive_metadata_matching() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (filtered, page) in [(true, 0), (false, 0), (false, 1), (false, 2)] {
                let mut stream = listener.accept().unwrap().0;
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let url = Url::parse(&format!(
                    "http://{address}{}",
                    request.split_whitespace().nth(1).unwrap()
                ))
                .unwrap();
                assert_eq!(url.path(), "/studies");
                let pairs: BTreeMap<_, _> = url.query_pairs().collect();
                assert_eq!(pairs["offset"], page.to_string());
                assert_eq!(pairs["StudyDate"], "20261114-20261120");
                assert_eq!(pairs["ModalitiesInStudy"], "CT");
                assert_eq!(
                    pairs.get("PatientName").map(|v| v.as_ref()),
                    filtered.then_some("*ИВАНОВ*")
                );
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let body = match (filtered, page) {
                    (false, 0) => serde_json::json!([{
                        "0020000D":{"vr":"UI","Value":["1.2.3.1"]},
                        "00100010":{"vr":"PN","Value":[{"Alphabetic":"Test^Unrelated"}]}
                    }]),
                    (false, 1) => serde_json::json!([{
                        "0020000D":{"vr":"UI","Value":["1.2.3.2"]},
                        "00100010":{"vr":"PN","Value":[{"Alphabetic":"Ivanov^Test","Ideographic":"Иванов^Тест"}]}
                    }]),
                    _ => serde_json::json!([]),
                }.to_string();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/dicom+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let connection = Connection {
            transport: Transport::Web,
            name: "Case-sensitive QIDO test server".into(),
            url: format!("http://{address}"),
            ..Default::default()
        };
        let search = Search {
            term: "  иВаНоВ  ".into(),
            from: "2026-11-14".into(),
            through: "2026-11-20".into(),
            modality: "CT".into(),
            ..Default::default()
        };
        let result = connection.studies(&search, &PacsLog::default()).unwrap();
        assert_eq!(
            result
                .iter()
                .map(|study| study.uid.as_str())
                .collect::<Vec<_>>(),
            ["1.2.3.2"]
        );
        server.join().unwrap();
    }

    #[test]
    #[ignore = "requires the local DIMSE case-sensitive test SCP"]
    fn dimse_family_name_matches_mixed_case_from_scp() {
        let port = std::env::var("VOXEL_DIMSE_SEARCH_TEST_PORT").unwrap();
        let connection = Connection {
            dimse: dimse::Settings {
                ip: "127.0.0.1".into(),
                server_port: port,
                server_ae: "VOXELQA".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let result = connection
            .studies(
                &Search {
                    term: "иВаНоВ".into(),
                    from: "2026-11-14".into(),
                    through: "2026-11-20".into(),
                    modality: "CT".into(),
                    ..Default::default()
                },
                &PacsLog::default(),
            )
            .unwrap();
        assert_eq!(
            result
                .iter()
                .map(|study| study.uid.as_str())
                .collect::<Vec<_>>(),
            ["1.2.3.2"]
        );
        assert_eq!(result[0].patient.name.as_deref(), Some("Иванов Тест"));
    }

    #[test]
    fn qido_collects_all_results_with_short_server_pages() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for start in [0_usize, 27, 54, 73] {
                let mut stream = listener.accept().unwrap().0;
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                assert!(request.contains(&format!("offset={start} ")));
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                        break;
                    }
                }
                let entries: Vec<_> = (start..(start + 27).min(73)).map(|id| {
                    serde_json::json!({"0020000D":{"vr":"UI","Value":[format!("1.2.3.{id}")]}})
                }).collect();
                let body = serde_json::to_string(&entries).unwrap();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/dicom+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let connection = Connection {
            transport: Transport::Web,
            name: "QIDO test server".into(),
            url: format!("http://{address}"),
            ..Connection::default()
        };
        let studies = connection
            .studies(&Search::default(), &PacsLog::default())
            .unwrap();
        assert_eq!(studies.len(), 73);
        assert_eq!(studies.last().unwrap().uid, "1.2.3.72");
        server.join().unwrap();
    }

    #[test]
    fn multipart_reads_delimiters_split_across_chunks() {
        let mut bytes = b"--edge\r\n\r\n".to_vec();
        let body_size = 64 * 1024 - 7;
        bytes.resize(bytes.len() + body_size, 0x80);
        bytes.extend_from_slice(b"\r\n--edge\r\n\r\nlater\r\n--edge--");
        let mut parts = [Vec::new(), Vec::new()];
        let mut outputs = parts.iter_mut();
        copy_parts(bytes.as_slice(), "edge", || Ok(outputs.next().unwrap())).unwrap();
        assert_eq!(parts[0].len(), body_size);
        assert_eq!(parts[1], b"later");
    }

    #[test]
    fn multipart_keeps_binary_bytes_and_rejects_incomplete_responses() {
        let body = b"preamble\r\n--edge\r\nContent-Type: application/dicom\r\n\r\na\0\r\n--edgeX\r\nb\r\n--edge\r\n\r\nc\r\n--edge--\r\n";
        let mut parts = [Vec::new(), Vec::new()];
        let mut outputs = parts.iter_mut();
        copy_parts(&body[..], "edge", || Ok(outputs.next().unwrap())).unwrap();
        assert_eq!(parts, [b"a\0\r\n--edgeX\r\nb".to_vec(), b"c".to_vec()]);
        assert!(copy_parts(&body[..body.len() - 5], "edge", || Ok(io::sink())).is_err());
    }

    #[test]
    fn writes_large_multipart_instances_in_bounded_chunks() {
        struct CountWrites<'a>(&'a mut usize);
        impl Write for CountWrites<'_> {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                assert!(data.len() <= 128 * 1024);
                *self.0 += data.len();
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let payload = 4 * 1024 * 1024;
        let reader = (&b"--edge\r\n\r\n"[..])
            .chain(io::repeat(1).take(payload as u64))
            .chain(&b"\r\n--edge--\r\n"[..]);
        let mut total = [0];
        let mut output = total.iter_mut();
        copy_parts(reader, "edge", || Ok(CountWrites(output.next().unwrap()))).unwrap();
        assert_eq!(total, [payload]);
    }

    #[test]
    fn pacs_date_presets_cross_month_and_year_boundaries() {
        let date = |year, month, day| NaiveDate::from_ymd_opt(year, month, day).unwrap();
        let january = date(2026, 1, 1);
        let march = date(2024, 3, 31);
        assert_eq!(
            DatePreset::default().bounds(january),
            Some((january, january))
        );
        assert_eq!(
            DatePreset::Yesterday.bounds(january),
            Some((date(2025, 12, 31), date(2025, 12, 31)))
        );
        assert_eq!(
            DatePreset::Week.bounds(january),
            Some((date(2025, 12, 26), january))
        );
        assert_eq!(
            DatePreset::Month.bounds(march),
            Some((date(2024, 2, 29), march))
        );
    }

    #[test]
    fn pacs_date_query_encodes_single_inclusive_and_open_ranges() {
        let mut search = Search {
            from: "2026-11-20".into(),
            through: "20.11.2026".into(),
            ..Search::default()
        };
        assert_eq!(search.date_query().unwrap(), "20261120");
        search.from = "2026-11-14".into();
        assert_eq!(search.date_query().unwrap(), "20261114-20261120");
        search.from.clear();
        assert_eq!(search.date_query().unwrap(), "-20261120");
        search.from = "2026-11-21".into();
        assert!(search.date_query().is_err());
    }
}
