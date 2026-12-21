use crate::dicom::PatientInfo;
use crate::i18n::tr;
use crate::pacs::{Field, RemoteSeries, RemoteStudy, Search};
use crate::pacs_log::Trace;
use crate::pacs_progress::{DownloadProgress, TransferWriter};
use crate::study::{Timestamp, TimestampKind};
use anyhow::{Context, Result, bail, ensure};
use dicom_core::{DataElement, PrimitiveValue, Tag, VR, value::DataSetSequence};
use dicom_encoding::{text::SpecificCharacterSet, transfer_syntax::TransferSyntaxIndex};
use dicom_object::{FileMetaTableBuilder, InMemDicomObject, OpenFileOptions, mem::InMemElement};
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::{
    association::{
        Association, ClientAssociation, ClientAssociationOptions, ServerAssociationOptions,
        SyncAssociation,
    },
    pdu::{PDataValue, PDataValueType, Pdu, PresentationContextResultReason},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet, VecDeque},
    fs::File,
    io::{self, BufWriter, Write},
    net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const IMPLICIT_LE: &str = "1.2.840.10008.1.2";
const EXPLICIT_LE: &str = "1.2.840.10008.1.2.1";
const STORAGE_PREFIX: &str = "1.2.840.10008.5.1.4.1.1.";
const SYNTAXES: [&str; 13] = [
    EXPLICIT_LE,
    IMPLICIT_LE,
    "1.2.840.10008.1.2.4.50",
    "1.2.840.10008.1.2.4.51",
    "1.2.840.10008.1.2.4.57",
    "1.2.840.10008.1.2.4.70",
    "1.2.840.10008.1.2.4.80",
    "1.2.840.10008.1.2.4.81",
    "1.2.840.10008.1.2.4.90",
    "1.2.840.10008.1.2.4.91",
    "1.2.840.10008.1.2.4.201",
    "1.2.840.10008.1.2.4.202",
    "1.2.840.10008.1.2.5",
];
const STORAGE_SUFFIXES: &[&str] = &[
    "1", "1.1", "1.1.1", "1.2", "1.2.1", "1.3", "1.3.1", "2", "2.1", "2.2", "3", "3.1", "4", "4.1",
    "4.2", "4.3", "4.4", "6", "6.1", "6.2", "7", "7.1", "7.2", "7.3", "7.4", "12.1", "12.1.1",
    "12.2", "12.2.1", "20", "66.4", "66.5", "66.7", "77.1.1", "77.1.2", "77.1.4", "77.1.5.1",
    "77.1.6", "128", "128.1", "130", "481.1", "104.1", "88.11", "88.22", "88.33",
];

const TIMEOUT: Duration = Duration::from_secs(300);
const MESSAGE_ID: u16 = 1;
const SOP_CLASS: Tag = Tag(0, 0x0002);
const COMMAND: Tag = Tag(0, 0x0100);
const MESSAGE: Tag = Tag(0, 0x0110);
const RESPONDED_TO: Tag = Tag(0, 0x0120);
const MOVE_DESTINATION: Tag = Tag(0, 0x0600);
const PRIORITY: Tag = Tag(0, 0x0700);
const DATASET_TYPE: Tag = Tag(0, 0x0800);
const STATUS: Tag = Tag(0, 0x0900);
const SOP_INSTANCE: Tag = Tag(0, 0x1000);
const REMAINING: Tag = Tag(0, 0x1020);
const COMPLETED: Tag = Tag(0, 0x1021);
const ERROR_COMMENT: Tag = Tag(0, 0x0902);
const FAILED: Tag = Tag(0, 0x1022);
const WARNINGS: Tag = Tag(0, 0x1023);
const SERIES_UID: Tag = Tag(0x0020, 0x000e);
const STUDY_UID: Tag = Tag(0x0020, 0x000d);
const QUERY_LEVEL: Tag = Tag(0x0008, 0x0052);
const STUDY_DATE: Tag = Tag(0x0008, 0x0020);
const STUDY_TIME: Tag = Tag(0x0008, 0x0030);
const DESCRIPTION: Tag = Tag(0x0008, 0x1030);
const ACCESSION: Tag = Tag(0x0008, 0x0050);
const ANATOMIC_REGIONS: Tag = Tag(0x0008, 0x0063);
const MODALITIES: Tag = Tag(0x0008, 0x0061);
const PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
const PATIENT_ID: Tag = Tag(0x0010, 0x0020);
const STUDY_ID: Tag = Tag(0x0020, 0x0010);
const SERIES_COUNT: Tag = Tag(0x0020, 0x1206);
const INSTANCE_COUNT: Tag = Tag(0x0020, 0x1208);
const DATASET_PRESENT: u16 = 0;
const NO_DATASET: u16 = 0x0101;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Retrieval {
    #[default]
    Get,
    Move,
}

impl Retrieval {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Get => "C-GET",
            Self::Move => "C-MOVE",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub ip: String,
    pub server_port: String,
    pub server_ae: String,
    pub listener_port: String,
    pub local_ae: String,
    pub retrieval: Retrieval,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ip: String::new(),
            server_port: "104".into(),
            server_ae: String::new(),
            listener_port: "11112".into(),
            local_ae: "VOXEL".into(),
            retrieval: Retrieval::Get,
        }
    }
}

struct Network<'a> {
    server: SocketAddr,
    server_ae: &'a str,
    local_ae: &'a str,
    listener_port: u16,
}

impl Settings {
    fn network(&self) -> Result<Network<'_>> {
        let ip: IpAddr = self.ip.trim().parse().context(tr(
            "Укажите IPv4 или IPv6 сервера PACS",
            "Enter the IPv4 or IPv6 address of the PACS server",
        ))?;
        let server_port = port(&self.server_port).context(tr(
            "Порт PACS должен быть числом от 1 до 65535",
            "The PACS port must be between 1 and 65535",
        ))?;
        let listener_port = port(&self.listener_port).context(tr(
            "Порт слушателя должен быть числом от 1 до 65535",
            "The listener port must be between 1 and 65535",
        ))?;
        let server_ae = ae_title(&self.server_ae).context(tr(
            "Укажите корректный AE Title сервера (до 16 символов ASCII)",
            "Enter a valid server AE Title (up to 16 ASCII characters)",
        ))?;
        let local_ae = ae_title(&self.local_ae).context(tr(
            "Укажите корректный локальный AE Title (до 16 символов ASCII)",
            "Enter a valid local AE Title (up to 16 ASCII characters)",
        ))?;
        Ok(Network {
            server: SocketAddr::new(ip, server_port),
            server_ae,
            local_ae,
            listener_port,
        })
    }

    pub fn verify(&self, trace: &Trace<'_>) -> Result<()> {
        let network = trace.check("validate_endpoint", self.network())?;
        let mut wire = network.connect(Service::Echo, trace)?;
        trace.check("send_request", wire.request(Service::Echo, None, None))?;
        let (context, reply) = trace.check("read_response", wire.command_required())?;
        let status = trace.check(
            "decode_response",
            wire.response(context, &reply, Service::Echo),
        )?;
        trace.event("response", format_args!("status={status:04X}"));
        ensure!(status == 0, "C-ECHO: {status:04X}");
        trace.check("release_association", wire.association.release())?;
        Ok(())
    }

    pub fn studies(
        &self,
        search: &Search,
        name: Option<&crate::pacs::PatientNameQuery>,
        trace: &Trace<'_>,
    ) -> Result<Vec<RemoteStudy>> {
        let query = trace.check("build_query", search_dataset(search))?;
        let network = trace.check("validate_endpoint", self.network())?;
        let mut wire = network.connect(Service::Find, trace)?;
        let context = trace.check(
            "send_request",
            wire.request(Service::Find, Some(&query), None),
        )?;
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        loop {
            let (reply_context, reply) = trace.check("read_response", wire.command_required())?;
            let status = trace.check(
                "decode_response",
                wire.response(reply_context, &reply, Service::Find),
            )?;
            if matches!(status, 0xff00 | 0xff01) {
                let row = trace.check(
                    "read_study_metadata",
                    wire.dataset(context, 4 * 1024 * 1024),
                )?;
                if name.is_none_or(|filter| filter.matches(&field(&row, PATIENT_NAME)))
                    && let Some(row) = remote_study(&row)
                    && seen.insert(row.uid.clone())
                {
                    rows.push(row);
                }
            } else {
                trace.event(
                    "response",
                    format_args!("status={status:04X} studies={}", rows.len()),
                );
                ensure!(status == 0, "C-FIND: {status:04X}");
                break;
            }
        }
        trace.check("release_association", wire.association.release())?;
        Ok(rows)
    }

    pub fn series(&self, study: &str, trace: &Trace<'_>) -> Result<Vec<RemoteSeries>> {
        let query = InMemDicomObject::from_element_iter([
            string(QUERY_LEVEL, VR::CS, "SERIES"),
            string(STUDY_UID, VR::UI, study),
            string(SERIES_UID, VR::UI, ""),
            string(Tag(8, 0x103e), VR::LO, ""),
            string(Tag(8, 0x0060), VR::CS, ""),
            string(Tag(0x20, 0x1209), VR::IS, ""),
        ]);
        let mut wire = self.network()?.connect(Service::Find, trace)?;
        let context = wire.request(Service::Find, Some(&query), None)?;
        let mut rows = std::collections::BTreeMap::new();
        loop {
            let (reply_context, reply) = wire.command_required()?;
            let status = wire.response(reply_context, &reply, Service::Find)?;
            if !matches!(status, 0xff00 | 0xff01) {
                ensure!(status == 0, "C-FIND series: {status:04X}");
                break;
            }
            let row = wire.dataset(context, 4 * 1024 * 1024)?;
            let uid = field(&row, SERIES_UID);
            if crate::pacs::valid_uid(&uid) {
                rows.insert(
                    uid.clone(),
                    RemoteSeries {
                        uid,
                        title: field(&row, Tag(8, 0x103e)),
                        modality: field(&row, Tag(8, 0x0060)),
                        count: field(&row, Tag(0x20, 0x1209)).parse().ok(),
                    },
                );
            }
        }
        trace.check("release_association", wire.association.release())?;
        Ok(rows.into_values().collect())
    }

    pub fn retrieve(
        &self,
        study: &str,
        series: Option<&str>,
        allow_partial: bool,
        directory: &Path,
        trace: &Trace<'_>,
        progress: &DownloadProgress,
    ) -> Result<(Vec<PathBuf>, bool)> {
        let network = trace.check("validate_endpoint", self.network())?;
        let mut keys = vec![
            string(
                QUERY_LEVEL,
                VR::CS,
                if series.is_some() { "SERIES" } else { "STUDY" },
            ),
            string(STUDY_UID, VR::UI, study),
        ];
        if let Some(series) = series {
            keys.push(string(SERIES_UID, VR::UI, series));
        }
        let identifier = InMemDicomObject::from_element_iter(keys);
        if self.retrieval == Retrieval::Move {
            return network.retrieve_move(
                &identifier,
                study,
                series,
                allow_partial,
                directory,
                trace,
                progress,
            );
        }
        let mut wire = network.connect(Service::Get, trace)?;
        let storage_roles = wire
            .association
            .presentation_contexts()
            .iter()
            .any(|context| {
                accepted(context)
                    && context.abstract_syntax.starts_with(STORAGE_PREFIX)
                    && wire
                        .association
                        .requestor_roles_for(&context.abstract_syntax)
                        .scp
            });
        trace.event(
            "storage_roles",
            format_args!("requestor_scp={storage_roles}"),
        );
        ensure!(
            storage_roles,
            "{}",
            tr(
                "PACS не разрешил приём объектов через C-GET",
                "PACS did not negotiate storage roles for C-GET"
            )
        );
        trace.check(
            "send_request",
            wire.request(Service::Get, Some(&identifier), None),
        )?;
        let mut receiver = StoreReceiver::new(study, series, directory, progress);
        let result = wire.retrieve_result(Service::Get, Some(&mut receiver), trace, progress);
        let result =
            result.and_then(|_| trace.check("release_association", wire.association.release()));
        received(receiver.paths, result, allow_partial)
    }
}

fn received(
    paths: Vec<PathBuf>,
    result: Result<()>,
    allow_partial: bool,
) -> Result<(Vec<PathBuf>, bool)> {
    let complete = if allow_partial && !paths.is_empty() {
        result.is_ok()
    } else {
        result?;
        true
    };
    ensure!(!paths.is_empty(), "No DICOM objects received");
    Ok((paths, complete))
}

fn ae_title(field: &str) -> Option<&str> {
    let value = field.trim_matches(' ');
    (!value.is_empty()
        && value.len() <= 16
        && value
            .bytes()
            .all(|byte| (0x20..=0x7e).contains(&byte) && byte != b'\\'))
    .then_some(value)
}

fn port(field: &str) -> Option<u16> {
    field.trim().parse::<u16>().ok().filter(|value| *value != 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Service {
    Echo,
    Find,
    Get,
    Move,
}

impl Service {
    fn contexts(self) -> &'static [&'static str] {
        match self {
            Self::Echo => &["1.2.840.10008.1.1"],
            Self::Find => &["1.2.840.10008.5.1.4.1.2.2.1", "1.2.840.10008.5.1.4.1.2.1.1"],
            Self::Get => &["1.2.840.10008.5.1.4.1.2.2.3", "1.2.840.10008.5.1.4.1.2.1.3"],
            Self::Move => &["1.2.840.10008.5.1.4.1.2.2.2", "1.2.840.10008.5.1.4.1.2.1.2"],
        }
    }

    fn command(self) -> u16 {
        match self {
            Self::Echo => 0x0030,
            Self::Find => 0x0020,
            Self::Get => 0x0010,
            Self::Move => 0x0021,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Echo => "C-ECHO",
            Self::Find => "C-FIND",
            Self::Get => "C-GET",
            Self::Move => "C-MOVE",
        }
    }
}

impl Network<'_> {
    fn connect(
        &self,
        service: Service,
        trace: &Trace<'_>,
    ) -> Result<Wire<ClientAssociation<TcpStream>>> {
        trace.event(
            "outbound_association_start",
            format_args!(
                "remote={} called_ae={:?} calling_ae={:?} connect_timeout_ms=30000 io_timeout_ms={}",
                self.server,
                self.server_ae,
                self.local_ae,
                TIMEOUT.as_millis()
            ),
        );
        let mut options = ClientAssociationOptions::new()
            .calling_ae_title(self.local_ae)
            .called_ae_title(self.server_ae)
            .connection_timeout(Duration::from_secs(30))
            .read_timeout(TIMEOUT)
            .write_timeout(TIMEOUT)
            .max_pdu_length(65_536);
        for &sop in service.contexts() {
            options = options.with_presentation_context(sop, vec![EXPLICIT_LE, IMPLICIT_LE]);
        }
        if service == Service::Get {
            for suffix in STORAGE_SUFFIXES {
                let sop = format!("{STORAGE_PREFIX}{suffix}");
                options = options
                    .with_presentation_context(sop.clone(), SYNTAXES.map(str::to_owned).into())
                    .with_role_selection(sop, false, true);
            }
        }
        let mut association = trace
            .check("outbound_association", options.establish(self.server))
            .with_context(|| {
                format!(
                    "{} {} @ {}",
                    tr("Ошибка подключения к", "Could not connect to"),
                    self.server_ae,
                    self.server
                )
            })?;
        let local = association.inner_stream().local_addr().ok();
        let wire = Wire::new(association);
        let (context, class) = trace.check("query_context", wire.service_context(service))?;
        trace.event(
            "outbound_association_ready",
            format_args!(
                "local={local:?} context={context} query_sop_class={class} transfer_syntax={}",
                syntax_label(&wire.syntax(context)?)
            ),
        );
        if service == Service::Get {
            for context in wire
                .association
                .presentation_contexts()
                .iter()
                .filter(|context| context.abstract_syntax.starts_with(STORAGE_PREFIX))
            {
                let class = &context.abstract_syntax;
                let roles = wire.association.requestor_roles_for(class);
                trace.event("get_storage_context", format_args!(
                    "id={} outcome={:?} storage_sop_class={} transfer_syntax={} requestor_scp={}",
                    context.id, context.reason, storage_label(class), syntax_label(&context.transfer_syntax), roles.scp,
                ));
            }
        }
        Ok(wire)
    }

    fn retrieve_move(
        &self,
        identifier: &InMemDicomObject,
        study: &str,
        series: Option<&str>,
        allow_partial: bool,
        directory: &Path,
        trace: &Trace<'_>,
        progress: &DownloadProgress,
    ) -> Result<(Vec<PathBuf>, bool)> {
        let mut wire = self.connect(Service::Move, trace)?;
        let local_ip = trace
            .check(
                "outbound_local_address",
                wire.association.inner_stream().local_addr(),
            )?
            .ip();
        let address = SocketAddr::new(local_ip, self.listener_port);
        trace.event(
            "listener_bind_start",
            format_args!(
                "local={address} called_ae={:?} expected_peer_ip={}",
                self.local_ae,
                self.server.ip()
            ),
        );
        let listener = trace
            .check("listener_bind", TcpListener::bind(address))
            .with_context(|| {
                format!(
                    "{} {address}",
                    tr(
                        "Не удалось открыть слушатель C-MOVE на",
                        "Could not open the C-MOVE listener on"
                    )
                )
            })?;
        trace.check("listener_nonblocking", listener.set_nonblocking(true))?;
        trace.event("listener_ready", format_args!("local={address}"));
        let finished = AtomicBool::new(false);
        let active_socket = Mutex::new(None::<TcpStream>);
        thread::scope(|scope| {
            let receive = scope.spawn(|| -> Result<_> {
                let mut receiver = StoreReceiver::new(study, series, directory, progress);
                let mut callbacks = 0usize;
                let mut rejected_ip = 0usize;
                let result = (|| -> Result<()> {
                    while !finished.load(Ordering::Acquire) {
                        let (stream, peer) = match listener.accept() {
                            Ok(socket) => socket,
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(20));
                                continue;
                            }
                            Err(error) => return trace.check("listener_accept", Err(error)),
                        };
                        callbacks += 1;
                        if peer.ip() != self.server.ip() {
                            rejected_ip += 1;
                            if rejected_ip <= 20 {
                                trace.event("callback_rejected_ip", format_args!("remote={peer} expected_peer_ip={}", self.server.ip()));
                            }
                            continue;
                        }
                        trace.event("callback_tcp_accepted", format_args!("remote={peer}"));
                        {
                            let mut active = active_socket.lock().unwrap();
                            if finished.load(Ordering::Acquire) {
                                break;
                            }
                            *active = Some(trace.check("callback_socket_clone", stream.try_clone())?);
                        }
                        let result = self.receive_move(stream, &mut receiver, &finished, trace);
                        *active_socket.lock().unwrap() = None;
                        result?;
                    }
                    Ok(())
                })();
                trace.event("listener_end", format_args!(
                    "tcp_callbacks={callbacks} rejected_ip={rejected_ip} received_objects={} result={}",
                    receiver.paths.len(), if result.is_ok() { "ok" } else { "error" }
                ));
                Ok((receiver.paths, result))
            });
            trace.event(
                "move_request",
                format_args!("destination_ae={:?}", self.local_ae),
            );
            let result = trace
                .check(
                    "send_request",
                    wire.request(Service::Move, Some(identifier), Some(self.local_ae)),
                )
                .and_then(|_| wire.retrieve_result(Service::Move, None, trace, progress));
            finished.store(true, Ordering::Release);
            if let Some(stream) = active_socket.lock().unwrap().as_ref() {
                let _ = stream.shutdown(Shutdown::Read);
            }
            let paths = receive
                .join()
                .map_err(|_| anyhow::anyhow!("C-MOVE listener terminated"))?;
            let (paths, receiver_result) = paths?;
            let result = result
                .and(receiver_result)
                .and_then(|_| trace.check("release_association", wire.association.release()));
            received(paths, result, allow_partial)
        })
    }

    fn receive_move(
        &self,
        stream: TcpStream,
        receiver: &mut StoreReceiver<'_>,
        finished: &AtomicBool,
        trace: &Trace<'_>,
    ) -> Result<()> {
        let mut options = ServerAssociationOptions::new()
            .ae_title(self.local_ae)
            .accept_called_ae_title()
            .read_timeout(TIMEOUT)
            .write_timeout(TIMEOUT)
            .max_pdu_length(65_536);
        for syntax in SYNTAXES {
            options = options.with_transfer_syntax(syntax);
        }
        // Negotiate only Storage SOP Classes on the callback association.
        for suffix in STORAGE_SUFFIXES {
            options = options.with_abstract_syntax(format!("{STORAGE_PREFIX}{suffix}"));
        }
        let association = trace.check("callback_association", options.establish(stream))?;
        let peer_ae = ae_title(association.peer_ae_title()).unwrap_or("<invalid>");
        trace.event(
            "callback_association_ready",
            format_args!(
                "calling_ae={peer_ae:?} contexts={}",
                association.presentation_contexts().len()
            ),
        );
        for context in association.presentation_contexts() {
            trace.event(
                "callback_context",
                format_args!(
                    "id={} outcome={:?} storage_sop_class={} transfer_syntax={}",
                    context.id,
                    context.reason,
                    storage_label(&context.abstract_syntax),
                    syntax_label(&context.transfer_syntax),
                ),
            );
        }
        let mut wire = Wire::new(association);
        loop {
            match wire.command() {
                Ok(Some((context, command))) => {
                    trace.check(
                        "callback_store",
                        receiver.receive(&mut wire, context, &command, trace),
                    )?;
                }
                Ok(None) => {
                    trace.event("callback_released", format_args!(""));
                    return Ok(());
                }
                // The final C-MOVE response and the callback release run on different sockets.
                Err(_) if finished.load(Ordering::Acquire) => return Ok(()),
                Err(error) => return trace.check("callback_read_command", Err(error)),
            }
        }
    }
}

struct Wire<A> {
    association: A,
    pending: VecDeque<PDataValue>,
}

fn accepted(context: &dicom_ul::pdu::PresentationContextNegotiated) -> bool {
    context.reason == PresentationContextResultReason::Acceptance
}

impl<A: SyncAssociation<TcpStream>> Wire<A> {
    fn new(association: A) -> Self {
        Self {
            association,
            pending: VecDeque::new(),
        }
    }

    fn service_context(&self, service: Service) -> Result<(u8, String)> {
        service
            .contexts()
            .iter()
            .find_map(|sop| {
                self.association
                    .presentation_contexts()
                    .iter()
                    .find(|context| accepted(context) && &context.abstract_syntax == sop)
                    .map(|context| (context.id, context.abstract_syntax.clone()))
            })
            .with_context(|| {
                format!(
                    "{} {}",
                    tr("PACS не согласовал", "PACS did not negotiate"),
                    service.name()
                )
            })
    }

    fn syntax(&self, context: u8) -> Result<String> {
        self.association
            .presentation_contexts()
            .iter()
            .find(|item| accepted(item) && item.id == context)
            .map(|item| item.transfer_syntax.clone())
            .context("Unknown DIMSE presentation context")
    }

    fn send(&mut self, context: u8, kind: PDataValueType, data: &[u8]) -> Result<()> {
        const DEFAULT_LIMIT: u32 = 16_384;
        let maximum = self.association.peer_max_pdu_length();
        let maximum = if maximum == 0 { DEFAULT_LIMIT } else { maximum };
        // The PDU header and the PDV header together use 12 bytes.
        ensure!(maximum >= 14, "Invalid maximum PDU size");
        let size = (maximum as usize - 12) & !1;
        let mut chunks = data.chunks(size).peekable();
        while let Some(chunk) = chunks.next() {
            SyncAssociation::send(
                &mut self.association,
                &Pdu::PData {
                    data: vec![PDataValue {
                        presentation_context_id: context,
                        value_type: kind.clone(),
                        is_last: chunks.peek().is_none(),
                        data: chunk.to_vec(),
                    }],
                },
            )?;
        }
        Ok(())
    }

    fn send_command(
        &mut self,
        context: u8,
        elements: impl IntoIterator<Item = InMemElement>,
    ) -> Result<()> {
        let command = InMemDicomObject::command_from_element_iter(elements);
        let mut bytes = Vec::new();
        command.write_dataset_with_ts(&mut bytes, syntax(IMPLICIT_LE)?)?;
        self.send(context, PDataValueType::Command, &bytes)
    }

    fn request(
        &mut self,
        service: Service,
        dataset: Option<&InMemDicomObject>,
        destination: Option<&str>,
    ) -> Result<u8> {
        let (context, sop) = self.service_context(service)?;
        let mut fields = vec![
            string(SOP_CLASS, VR::UI, &sop),
            us(COMMAND, service.command()),
            us(MESSAGE, MESSAGE_ID),
            us(
                DATASET_TYPE,
                if dataset.is_some() {
                    DATASET_PRESENT
                } else {
                    NO_DATASET
                },
            ),
        ];
        if dataset.is_some() {
            fields.push(us(PRIORITY, 0));
        }
        if let Some(destination) = destination {
            fields.push(string(MOVE_DESTINATION, VR::AE, destination));
        }
        self.send_command(context, fields)?;
        if let Some(dataset) = dataset {
            let uid = self.syntax(context)?;
            let mut bytes = Vec::new();
            dataset.write_dataset_with_ts_cs(
                &mut bytes,
                syntax(&uid)?,
                SpecificCharacterSet::from_code("ISO_IR 192").unwrap(),
            )?;
            self.send(context, PDataValueType::Data, &bytes)?;
        }
        Ok(context)
    }

    fn next(&mut self) -> Result<Option<PDataValue>> {
        loop {
            if let Some(value) = self.pending.pop_front() {
                return Ok(Some(value));
            }
            match SyncAssociation::receive(&mut self.association)? {
                Pdu::PData { data } => self.pending.extend(data),
                Pdu::ReleaseRQ => {
                    SyncAssociation::send(&mut self.association, &Pdu::ReleaseRP)?;
                    return Ok(None);
                }
                pdu => bail!("Unexpected DIMSE PDU: {}", pdu.short_description()),
            }
        }
    }

    fn payload(
        &mut self,
        mut part: PDataValue,
        context: u8,
        kind: PDataValueType,
        mut output: impl Write,
        limit: Option<usize>,
    ) -> Result<()> {
        let mut length = 0usize;
        loop {
            ensure!(
                part.presentation_context_id == context && part.value_type == kind,
                "Unexpected DIMSE fragment"
            );
            if let Some(limit) = limit {
                length = length.saturating_add(part.data.len());
                ensure!(
                    length <= limit,
                    "DIMSE command or identifier exceeds its size limit"
                );
            }
            output.write_all(&part.data)?;
            if part.is_last {
                return Ok(());
            }
            part = self.next()?.context("DIMSE message ended mid-fragment")?;
        }
    }

    fn command(&mut self) -> Result<Option<(u8, InMemDicomObject)>> {
        let Some(first) = self.next()? else {
            return Ok(None);
        };
        let context = first.presentation_context_id;
        let mut bytes = Vec::new();
        self.payload(
            first,
            context,
            PDataValueType::Command,
            &mut bytes,
            Some(1024 * 1024),
        )?;
        let command =
            InMemDicomObject::read_dataset_with_ts(bytes.as_slice(), syntax(IMPLICIT_LE)?)?;
        Ok(Some((context, command)))
    }

    fn command_required(&mut self) -> Result<(u8, InMemDicomObject)> {
        self.command()?.context(tr(
            "PACS закрыл соединение до ответа",
            "PACS closed the association before responding",
        ))
    }

    fn dataset(&mut self, context: u8, limit: usize) -> Result<InMemDicomObject> {
        let uid = self.syntax(context)?;
        let mut bytes = Vec::new();
        self.dataset_to(context, &mut bytes, Some(limit))?;
        Ok(InMemDicomObject::read_dataset_with_ts(
            bytes.as_slice(),
            syntax(&uid)?,
        )?)
    }

    fn dataset_to(&mut self, context: u8, output: impl Write, limit: Option<usize>) -> Result<()> {
        let first = self.next()?.context("Missing DIMSE dataset")?;
        self.payload(first, context, PDataValueType::Data, output, limit)
    }

    fn response_status(
        &self,
        context: u8,
        reply: &InMemDicomObject,
        service: Service,
    ) -> Result<u16> {
        ensure!(
            context == self.service_context(service)?.0
                && number(reply, COMMAND)? == (service.command() | 0x8000)
                && number(reply, RESPONDED_TO)? == MESSAGE_ID,
            "Unexpected {} response",
            service.name()
        );
        number(reply, STATUS)
    }

    fn response(&mut self, context: u8, reply: &InMemDicomObject, service: Service) -> Result<u16> {
        let status = self.response_status(context, reply, service)?;
        if !(service == Service::Find && matches!(status, 0xff00 | 0xff01))
            && number(reply, DATASET_TYPE)? != NO_DATASET
        {
            self.dataset_to(context, io::sink(), Some(4 * 1024 * 1024))?;
        }
        Ok(status)
    }

    fn retrieve_result(
        &mut self,
        service: Service,
        mut receiver: Option<&mut StoreReceiver<'_>>,
        trace: &Trace<'_>,
        progress: &DownloadProgress,
    ) -> Result<()> {
        // C-MOVE data arrives on a second socket. A quiet control connection
        // is not a stalled download. Monitor actual payload on either transport.
        let socket = self.association.inner_stream().try_clone()?;
        socket.set_read_timeout(None)?;
        let finished = AtomicBool::new(false);
        thread::scope(|scope| {
            let watch = scope.spawn(|| {
                let mut bytes = progress.snapshot().bytes;
                let mut last = std::time::Instant::now();
                let mut limit = TIMEOUT;
                while !finished.load(Ordering::Acquire) {
                    let current = progress.snapshot().bytes;
                    if current != bytes {
                        bytes = current;
                        last = std::time::Instant::now();
                        limit = Duration::from_secs(180);
                    }
                    if progress.cancelled() || last.elapsed() >= limit {
                        let _ = socket.shutdown(Shutdown::Both);
                        break;
                    }
                    thread::park_timeout(Duration::from_millis(100));
                }
                let _ = socket.set_read_timeout(Some(TIMEOUT));
            });
            let result = self.read_retrieval(service, receiver.take(), trace, progress);
            finished.store(true, Ordering::Release);
            watch.thread().unpark();
            result
        })
    }

    fn read_retrieval(
        &mut self,
        service: Service,
        mut receiver: Option<&mut StoreReceiver<'_>>,
        trace: &Trace<'_>,
        progress: &DownloadProgress,
    ) -> Result<()> {
        let mut pending = 0usize;
        let mut last_failed = None;
        let mut last_warnings = None;
        loop {
            let (context, reply) = trace.check("read_response", self.command_required())?;
            if trace.check("read_command_field", number(&reply, COMMAND))? == 0x0001
                && let Some(receiver) = receiver.as_deref_mut()
            {
                trace.check(
                    "receive_store",
                    receiver.receive(self, context, &reply, trace),
                )?;
                continue;
            }
            let status = trace.check(
                "decode_response",
                self.response_status(context, &reply, service),
            )?;
            let remaining = number(&reply, REMAINING).ok();
            let completed = number(&reply, COMPLETED).ok();
            let failed = number(&reply, FAILED).ok();
            let warnings = number(&reply, WARNINGS).ok();
            let has_identifier = trace
                .check("read_response_dataset_type", number(&reply, DATASET_TYPE))?
                != NO_DATASET;
            let is_pending = status == 0xff00;
            if let (Some(remaining), Some(completed), Some(failed), Some(warnings)) =
                (remaining, completed, failed, warnings)
            {
                progress.set_total(
                    [remaining, completed, failed, warnings]
                        .into_iter()
                        .map(usize::from)
                        .sum(),
                );
            }
            if is_pending {
                pending += 1;
            }
            if !is_pending
                || pending == 1
                || pending % 100 == 0
                || failed != last_failed
                || warnings != last_warnings
            {
                trace.event("response", format_args!(
                    "status={status:04X} remaining={} completed={} failed={} warnings={} identifier={has_identifier} error_comment_present={}",
                    count_label(remaining), count_label(completed), count_label(failed), count_label(warnings),
                    reply.element(ERROR_COMMENT).is_ok()
                ));
                last_failed = failed;
                last_warnings = warnings;
            }
            if has_identifier {
                trace.check(
                    "discard_response_identifier",
                    self.dataset_to(context, io::sink(), Some(4 * 1024 * 1024)),
                )?;
            }
            if is_pending {
                continue;
            }
            if service == Service::Move && status == 0xa801 {
                bail!(
                    "C-MOVE A801: {}",
                    tr(
                        "PACS не знает локальный AE Title. Зарегистрируйте AE Title, IP компьютера и порт слушателя на сервере.",
                        "The PACS does not know the local AE Title. Register the AE Title, workstation IP and listener port on the server."
                    )
                );
            }
            let failed = failed.unwrap_or_default();
            let warnings = warnings.unwrap_or_default();
            ensure!(
                status == 0 && failed == 0 && warnings == 0,
                "{} {status:04X} ({} {failed}, {} {warnings})",
                service.name(),
                tr("ошибок", "failed"),
                tr("предупреждений", "warnings"),
            );
            return Ok(());
        }
    }
}

struct StoreReceiver<'a> {
    study: &'a str,
    directory: &'a Path,
    progress: &'a DownloadProgress,
    paths: Vec<PathBuf>,
    series: Option<&'a str>,
    seen_contexts: HashSet<(String, String)>,
}

impl<'a> StoreReceiver<'a> {
    fn new(
        study: &'a str,
        series: Option<&'a str>,
        directory: &'a Path,
        progress: &'a DownloadProgress,
    ) -> Self {
        Self {
            study,
            directory,
            progress,
            paths: Vec::new(),
            series,
            seen_contexts: HashSet::new(),
        }
    }

    fn receive<A: SyncAssociation<TcpStream>>(
        &mut self,
        wire: &mut Wire<A>,
        context: u8,
        command: &InMemDicomObject,
        trace: &Trace<'_>,
    ) -> Result<()> {
        let command_code = trace.check("read_store_command", number(command, COMMAND))?;
        let has_dataset =
            trace.check("read_store_dataset_type", number(command, DATASET_TYPE))? != NO_DATASET;
        if command_code != 1 || !has_dataset {
            trace.event(
                "invalid_store_command",
                format_args!("code={command_code:04X} has_dataset={has_dataset}"),
            );
            bail!("Expected C-STORE with a dataset");
        }
        let class = field(command, SOP_CLASS);
        let instance = field(command, SOP_INSTANCE);
        let valid_instance = valid_uid(&instance);
        let valid_class = class.starts_with(STORAGE_PREFIX) && valid_uid(&class);
        let matches_context = wire
            .association
            .presentation_contexts()
            .iter()
            .any(|item| accepted(item) && item.id == context && item.abstract_syntax == class);
        if !(valid_instance && valid_class && matches_context) {
            trace.event("invalid_store_context", format_args!(
                "id={context} valid_class={valid_class} valid_instance={valid_instance} matches_context={matches_context}"
            ));
            bail!("Invalid C-STORE SOP Class or Instance UID");
        }
        let message = trace.check("read_store_message_id", number(command, MESSAGE))?;
        let result = self.save(wire, context, &class, &instance, trace);
        let status = if result.is_ok() { 0 } else { 0xc000 };
        if result.is_err() || self.paths.len() <= 1 || self.paths.len() % 100 == 0 {
            trace.event("store_response", format_args!(
                "status={status:04X} context={context} storage_sop_class={} received_objects={}",
                storage_label(&class), self.paths.len(),
            ));
        }
        // A failed parse follows a fully consumed dataset. If a write fails before
        // its end, return the failure and close the association after this response.
        trace.check(
            "send_store_response",
            wire.send_command(
                context,
                [
                    us(COMMAND, 0x8001),
                    us(RESPONDED_TO, message),
                    us(DATASET_TYPE, NO_DATASET),
                    string(SOP_CLASS, VR::UI, &class),
                    string(SOP_INSTANCE, VR::UI, &instance),
                    us(STATUS, status),
                ],
            ),
        )?;
        result
    }

    fn save<A: SyncAssociation<TcpStream>>(
        &mut self,
        wire: &mut Wire<A>,
        context: u8,
        class: &str,
        instance: &str,
        trace: &Trace<'_>,
    ) -> Result<()> {
        ensure!(
            self.paths.len() < 100_000,
            "Too many instances in the retrieved study"
        );
        let syntax = trace.check("store_context", wire.syntax(context))?;
        let first_for_context = self
            .seen_contexts
            .insert((class.to_owned(), syntax.clone()));
        if first_for_context {
            trace.event(
                "store_dataset_begin",
                format_args!(
                    "object={} context={context} storage_sop_class={} transfer_syntax={}",
                    self.paths.len() + 1,
                    storage_label(class),
                    syntax_label(&syntax),
                ),
            );
        }
        let path = self.directory.join(format!("{:06}.dcm", self.paths.len()));
        let mut writer = trace
            .check("create_cache_file", File::create_new(&path))
            .map(BufWriter::new)?;
        trace.check(
            "write_dicom_preamble",
            writer
                .write_all(&[0; 128])
                .and_then(|_| writer.write_all(b"DICM")),
        )?;
        let meta = trace.check(
            "build_dicom_meta",
            FileMetaTableBuilder::new()
                .media_storage_sop_class_uid(class)
                .media_storage_sop_instance_uid(instance)
                .transfer_syntax(syntax)
                .build(),
        )?;
        trace.check("write_dicom_meta", meta.write(&mut writer))?;
        let mut counted = TransferWriter::new(&mut writer, self.progress);
        let transfer = wire.dataset_to(context, &mut counted, None);
        let bytes = counted.bytes();
        if first_for_context || transfer.is_err() || bytes >= 64 * 1024 * 1024 {
            trace.event(
                "store_dataset_bytes",
                format_args!(
                    "object={} context={context} bytes={bytes} complete={}",
                    self.paths.len() + 1,
                    transfer.is_ok(),
                ),
            );
        }
        trace.check("stream_store_dataset", transfer)?;
        trace.check("flush_cache_file", writer.flush())?;
        drop(writer);
        let header = trace.check(
            "read_received_header",
            OpenFileOptions::new()
                .read_until(Tag(0x7fe0, 0x0010))
                .open_file(&path),
        )?;
        let study_matches = field(&header, STUDY_UID) == self.study;
        let series_matches = self
            .series
            .is_none_or(|uid| field(&header, SERIES_UID) == uid);
        let class_matches = field(&header, Tag(0x0008, 0x0016)) == class;
        let instance_matches = field(&header, Tag(0x0008, 0x0018)) == instance;
        if !(study_matches && series_matches && class_matches && instance_matches) {
            trace.event("received_header_mismatch", format_args!(
                "study_matches={study_matches} series_matches={series_matches} class_matches={class_matches} instance_matches={instance_matches}"
            ));
            bail!("C-STORE dataset does not match the requested study or the command UIDs");
        }
        self.paths.push(path);
        self.progress.received_object();
        Ok(())
    }
}

fn count_label(count: Option<u16>) -> String {
    count.map_or_else(|| "-".into(), |count| count.to_string())
}

fn syntax_label(uid: &str) -> &str {
    if SYNTAXES.contains(&uid) {
        uid
    } else {
        "<unrecognized>"
    }
}

fn storage_label(uid: &str) -> &str {
    if uid
        .strip_prefix(STORAGE_PREFIX)
        .is_some_and(|suffix| STORAGE_SUFFIXES.contains(&suffix))
    {
        uid
    } else {
        "<unsupported>"
    }
}

fn syntax(uid: &str) -> Result<&'static dicom_encoding::TransferSyntax> {
    TransferSyntaxRegistry
        .get(uid)
        .with_context(|| format!("Unknown DICOM transfer syntax {uid}"))
}

fn us(tag: Tag, value: u16) -> InMemElement {
    DataElement::new(tag, VR::US, PrimitiveValue::from(value))
}

fn string(tag: Tag, vr: VR, value: &str) -> InMemElement {
    DataElement::new(tag, vr, PrimitiveValue::from(value))
}

fn number(object: &InMemDicomObject, tag: Tag) -> Result<u16> {
    Ok(object.element(tag)?.to_int::<u16>()?)
}

fn field(object: &InMemDicomObject, tag: Tag) -> String {
    object
        .element(tag)
        .ok()
        .and_then(|element| element.to_str().ok())
        .map(|value| value.trim_matches([' ', '\0']).to_owned())
        .unwrap_or_default()
}

fn valid_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 64
        && uid
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn search_dataset(search: &Search) -> Result<InMemDicomObject> {
    let date = search.date_query()?;
    let query_value = |field| {
        if search.field == field {
            search.term.trim()
        } else {
            ""
        }
    };
    Ok(InMemDicomObject::from_element_iter([
        string(Tag(0x0008, 0x0005), VR::CS, "ISO_IR 192"),
        string(QUERY_LEVEL, VR::CS, "STUDY"),
        string(STUDY_DATE, VR::DA, &date),
        string(STUDY_TIME, VR::TM, ""),
        string(ACCESSION, VR::SH, query_value(Field::Accession)),
        string(DESCRIPTION, VR::LO, ""),
        string(MODALITIES, VR::CS, &search.modality),
        DataElement::new(ANATOMIC_REGIONS, VR::SQ, DataSetSequence::empty()),
        string(PATIENT_NAME, VR::PN, query_value(Field::Patient)),
        string(PATIENT_ID, VR::LO, query_value(Field::PatientId)),
        string(Tag(0x0010, 0x0030), VR::DA, ""),
        string(Tag(0x0010, 0x0040), VR::CS, ""),
        string(STUDY_UID, VR::UI, ""),
        string(STUDY_ID, VR::SH, ""),
        string(SERIES_COUNT, VR::IS, ""),
        string(INSTANCE_COUNT, VR::IS, ""),
    ]))
}

fn remote_study(row: &InMemDicomObject) -> Option<RemoteStudy> {
    let uid = field(row, STUDY_UID);
    if !valid_uid(&uid) {
        return None;
    }
    let date = field(row, STUDY_DATE);
    let time = field(row, STUDY_TIME);
    let optional = |tag| {
        let value = field(row, tag);
        (!value.is_empty()).then_some(value)
    };
    let regions = row
        .element(ANATOMIC_REGIONS)
        .ok()
        .and_then(|e| e.items())
        .unwrap_or_default()
        .iter()
        .map(|item| field(item, Tag(0x0008, 0x0104)))
        .filter(|value| !value.is_empty())
        .collect::<BTreeSet<_>>();
    Some(RemoteStudy {
        uid,
        title: field(row, DESCRIPTION),
        area: if regions.is_empty() {
            field(row, Tag(0x0018, 0x0015))
        } else {
            regions.into_iter().collect::<Vec<_>>().join(", ")
        },
        stamp: Timestamp::new(&date, Some(&time), TimestampKind::Study),
        patient: PatientInfo::read(row),
        study_id: optional(STUDY_ID),
        series_count: optional(SERIES_COUNT),
        instances: optional(INSTANCE_COUNT),
        modalities: field(row, MODALITIES)
            .split('\\')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect(),
    })
}
