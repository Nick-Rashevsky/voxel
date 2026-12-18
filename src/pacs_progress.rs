use std::{
    io::{self, Write},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
};

#[derive(Default)]
pub struct DownloadProgress {
    series_index: AtomicUsize,
    series_total: AtomicUsize,
    cancelled: AtomicBool,
    pub retry: AtomicUsize,
    bytes: AtomicU64,
    received: AtomicUsize,
    expected: AtomicUsize,
    complete: AtomicBool,
}

impl DownloadProgress {
    pub fn new(expected: Option<usize>) -> Self {
        Self {
            expected: AtomicUsize::new(expected.unwrap_or(0)),
            ..Self::default()
        }
    }

    pub fn select_series(&self, index: usize, total: usize) {
        self.series_index.store(index, Relaxed);
        self.series_total.store(total, Relaxed);
    }

    pub fn series(&self) -> (usize, usize) {
        (
            self.series_index.load(Relaxed),
            self.series_total.load(Relaxed),
        )
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
    pub fn set_received(&self, n: usize) {
        self.received.store(n, Relaxed);
    }
    pub fn set_total(&self, expected: usize) {
        if expected > 0 {
            self.expected.store(expected, Relaxed);
        }
    }

    pub fn received_object(&self) {
        self.received.fetch_add(1, Relaxed);
    }

    pub fn finish(&self) {
        self.complete.store(true, Relaxed);
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            complete: self.complete.load(Relaxed),
            bytes: self.bytes.load(Relaxed),
            received: self.received.load(Relaxed),
            expected: self.expected.load(Relaxed),
        }
    }
}

pub struct Snapshot {
    pub complete: bool,
    pub bytes: u64,
    pub received: usize,
    pub expected: usize,
}

impl Snapshot {
    pub fn fraction(&self) -> Option<f32> {
        if self.complete {
            Some(1.0)
        } else if self.expected > 0 && self.received <= self.expected {
            Some(self.received as f32 / self.expected as f32)
        } else {
            None
        }
    }
}

pub struct TransferWriter<'a, W> {
    writer: W,
    progress: &'a DownloadProgress,
    bytes: usize,
    finish_part_on_flush: bool,
}

impl<'a, W> TransferWriter<'a, W> {
    pub fn new(writer: W, progress: &'a DownloadProgress) -> Self {
        Self {
            writer,
            progress,
            bytes: 0,
            finish_part_on_flush: false,
        }
    }

    pub fn part_writer(writer: W, progress: &'a DownloadProgress) -> Self {
        Self {
            finish_part_on_flush: true,
            ..Self::new(writer, progress)
        }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl<W: Write> Write for TransferWriter<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.progress.cancelled() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let count = self.writer.write(data)?;
        self.bytes = self.bytes.saturating_add(count);
        self.progress.bytes.fetch_add(count as u64, Relaxed);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()?;
        // The WADO parser flushes when it finds the end of a complete MIME part.
        if std::mem::take(&mut self.finish_part_on_flush) {
            self.progress.received_object();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_bytes_during_transfer_and_objects_on_completion() {
        let progress = DownloadProgress::new(None);
        assert_eq!(progress.snapshot().fraction(), None);
        progress.set_total(2);
        let mut part = TransferWriter::part_writer(Vec::new(), &progress);
        part.write_all(b"DICOM").unwrap();
        assert_eq!(progress.snapshot().bytes, 5);
        assert_eq!(progress.snapshot().fraction(), Some(0.0));
        part.flush().unwrap();
        part.flush().unwrap();
        assert_eq!(progress.snapshot().fraction(), Some(0.5));
        progress.received_object();
        assert_eq!(progress.snapshot().fraction(), Some(1.0));
        progress.finish();
        assert_eq!(progress.snapshot().fraction(), Some(1.0));
    }
}
