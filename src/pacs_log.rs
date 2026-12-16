use anyhow::Result;
use chrono::{SecondsFormat, Utc};
use dicom_ul::association::Error as AssociationError;
use std::{
    collections::VecDeque,
    fmt,
    io::{self, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

const LOG_LIMIT: usize = 512 * 1024;

#[derive(Clone, Default)]
pub struct PacsLog(Arc<Journal>);

#[derive(Default)]
struct Journal {
    events: Mutex<Events>,
    next_operation: AtomicU64,
}

#[derive(Default)]
struct Events {
    lines: VecDeque<String>,
    bytes: usize,
    dropped: u64,
}

impl Events {
    fn push(&mut self, line: String, limit: usize) {
        self.bytes += line.len();
        self.lines.push_back(line);
        while self.bytes > limit {
            let line = self.lines.pop_front().expect("log contains the new line");
            self.bytes -= line.len();
            self.dropped += 1;
        }
    }
}

impl PacsLog {
    pub fn run<T>(
        &self,
        operation: &'static str,
        action: impl FnOnce(&Trace<'_>) -> Result<T>,
    ) -> Result<T> {
        let trace = Trace {
            log: self,
            id: self.0.next_operation.fetch_add(1, Ordering::Relaxed) + 1,
            operation,
            start: Instant::now(),
        };
        trace.event("begin", format_args!(""));
        let result = action(&trace);
        trace.event(
            "end",
            format_args!("result={}", if result.is_ok() { "ok" } else { "error" }),
        );
        result
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let directory = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "Expected a full file path")
            })?;
        // Take a snapshot so the network worker can continue while the file is written.
        let snapshot = {
            let events = self.0.events.lock().unwrap();
            let mut output = format!(
                "Voxel DICOM {} | PACS diagnostic log | {}-{}\n                 Timestamps: UTC | Elapsed time: milliseconds | Discarded events: {}\n",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH,
                events.dropped
            );
            for line in &events.lines {
                output.push_str(line);
            }
            output
        };
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(snapshot.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        Ok(())
    }
}

pub struct Trace<'a> {
    log: &'a PacsLog,
    id: u64,
    operation: &'static str,
    start: Instant,
}

impl Trace<'_> {
    pub fn event(&self, stage: &'static str, fields: fmt::Arguments<'_>) {
        let mut events = self.log.0.events.lock().unwrap();
        let line = format!(
            "{} op={} command={} elapsed_ms={} {} {}\n",
            Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            self.id,
            self.operation,
            self.start.elapsed().as_millis(),
            stage,
            fields,
        );
        events.push(line, LOG_LIMIT);
    }

    pub fn check<T, E: Into<anyhow::Error>>(
        &self,
        stage: &'static str,
        result: std::result::Result<T, E>,
    ) -> Result<T> {
        result.map_err(|error| {
            let error = error.into();
            self.error(stage, &error);
            error
        })
    }

    pub fn error(&self, stage: &'static str, error: &anyhow::Error) {
        // Error strings from HTTP, DICOM and the filesystem may contain identifiers,
        // URLs, response contents or paths. Use only typed diagnostic fields.
        let association = error.downcast_ref::<AssociationError>();
        let io = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<io::Error>());
        let http = error.downcast_ref::<reqwest::Error>();
        if let Some(AssociationError::Rejected { association_rj, .. }) = association {
            self.event(
                stage,
                format_args!(
                    "result=error association=Rejected rejection_result={:?} rejection_source={:?}",
                    association_rj.result, association_rj.source
                ),
            );
        } else if let Some(http) = http {
            self.event(stage, format_args!(
                "result=error http_connect={} http_timeout={} http_body={} http_decode={} http_status={:?}",
                http.is_connect(), http.is_timeout(), http.is_body(), http.is_decode(),
                http.status().map(|status| status.as_u16()),
            ));
        } else {
            let association = match association {
                Some(AssociationError::Connect { .. }) => "Connect",
                Some(AssociationError::Timeout { .. }) => "Timeout",
                Some(AssociationError::ConnectionClosed { .. }) => "ConnectionClosed",
                Some(AssociationError::NoAcceptedPresentationContexts { .. }) => {
                    "NoAcceptedPresentationContexts"
                }
                Some(AssociationError::UnexpectedPdu { .. }) => "UnexpectedPdu",
                Some(AssociationError::UnknownPdu { .. }) => "UnknownPdu",
                Some(AssociationError::WireSend { .. } | AssociationError::SendPdu { .. }) => {
                    "SendPdu"
                }
                Some(AssociationError::WireRead { .. } | AssociationError::ReceivePdu { .. }) => {
                    "ReceivePdu"
                }
                Some(AssociationError::Aborted { .. }) => "Aborted",
                Some(_) => "other",
                None => "-",
            };
            self.event(
                stage,
                format_args!(
                    "result=error association={} io_kind={:?} os_code={:?}",
                    association,
                    io.map(io::Error::kind),
                    io.and_then(io::Error::raw_os_error),
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_structured_errors_without_text_and_preserves_existing_files() {
        let log = PacsLog::default();
        let error = log.run::<()>("C-MOVE", |trace| {
            trace.check(
                "receive",
                Err(io::Error::new(io::ErrorKind::TimedOut, "private text")),
            )
        });
        assert!(error.is_err());
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("pacs.log");
        log.save(&file).unwrap();
        let output = std::fs::read_to_string(&file).unwrap();
        assert!(output.contains("command=C-MOVE"));
        assert!(output.contains("receive result=error"));
        assert!(output.contains("TimedOut"));
        assert!(!output.contains("private text"));
        assert_eq!(
            log.save(&file).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(output, std::fs::read_to_string(&file).unwrap());
    }

    #[test]
    fn discards_complete_oldest_events_at_limit() {
        let mut events = Events::default();
        events.push("first\n".into(), 13);
        events.push("second\n".into(), 13);
        events.push("last\n".into(), 13);
        assert_eq!(events.dropped, 1);
        assert_eq!(events.bytes, 12);
        assert_eq!(events.lines, ["second\n", "last\n"]);
    }
}
