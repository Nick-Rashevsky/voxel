use super::*;
use std::sync::{Arc, atomic::Ordering::Relaxed};

impl Connection {
    #[cfg(test)]
    pub fn cache_study(
        &self,
        study: &str,
        series: Option<&str>,
        expected: Option<u64>,
        _allow_partial: bool,
        root: &Path,
        log: &PacsLog,
        progress: &DownloadProgress,
    ) -> Result<CachedStudy> {
        self.download(study, series, expected, root, log, progress, |_| {})
    }

    pub fn download(
        &self,
        study: &str,
        requested: Option<&str>,
        expected: Option<u64>,
        root: &Path,
        log: &PacsLog,
        progress: &DownloadProgress,
        mut publish: impl FnMut(CachedStudy),
    ) -> Result<CachedStudy> {
        ensure!(
            valid_uid(study) && requested.is_none_or(valid_uid),
            "Invalid UID"
        );
        let directory = Arc::new(
            tempfile::Builder::new()
                .prefix("voxel-pacs-")
                .tempdir_in(root)?,
        );
        let inventory = if requested.is_none() && !progress.cancelled() {
            self.series(study, log).unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut plan: Vec<_> = inventory
            .iter()
            .map(|s| {
                (
                    Some(s.uid.as_str()),
                    s.count
                        .or_else(|| if inventory.len() == 1 { expected } else { None }),
                )
            })
            .collect();
        if plan.is_empty() {
            plan.push((requested, expected));
        }
        let mut paths = Vec::new();
        let mut seen = BTreeMap::new();
        let mut counts = BTreeMap::new();
        let mut ready = BTreeSet::new();
        let mut complete = true;
        let mut failure = None;
        let total = plan.len();
        for (index, (uid, count)) in plan.into_iter().enumerate() {
            progress.select_series(index + 1, total);
            if progress.cancelled() {
                complete = false;
                break;
            }
            if let (Some(id), Some(n)) = (uid, count) {
                counts.insert(id.to_owned(), n);
            }
            let start = paths.len();
            let mut ok = false;
            for attempt in 0..3 {
                if progress.cancelled() {
                    break;
                }
                progress.retry.store(attempt, Relaxed);
                if attempt > 0 {
                    std::thread::sleep(Duration::from_millis(250 * attempt as u64));
                }
                if progress.cancelled() {
                    break;
                }
                let staging = tempfile::tempdir_in(directory.path())?;
                let mut incoming = Vec::new();
                let result = log.run("PACS-RETRIEVE", |trace| match self.transport {
                    Transport::Dimse => {
                        let (files, status) = self.dimse.retrieve(
                            study,
                            uid,
                            true,
                            staging.path(),
                            trace,
                            progress,
                        )?;
                        incoming = files;
                        Ok(status)
                    }
                    Transport::Web => {
                        let session = self.web_session()?;
                        let url = match uid {
                            Some(id) => session.url(&["studies", study, "series", id])?,
                            None => session.url(&["studies", study])?,
                        };
                        wado::receive(url, session.token, staging.path(), progress, &mut incoming)
                    }
                });
                let mut valid = true;
                for path in incoming {
                    let Ok((series, sop)) = dicom::cache_identity(&path, study) else {
                        valid = false;
                        continue;
                    };
                    if uid.is_some_and(|id| id != series) {
                        valid = false;
                        continue;
                    }
                    if let Some(previous) = seen.get(&sop) {
                        if previous != &series {
                            valid = false;
                        }

                        continue;
                    }
                    let dest = directory.path().join(format!("{}.dcm", paths.len()));
                    fs::rename(path, &dest)?;
                    paths.push(dest);
                    seen.insert(sop, series);
                }
                progress.set_received(paths.len());
                if let Some(total) = expected {
                    progress.set_total(total as usize);
                }
                match result {
                    Ok(true) => {
                        ok = valid
                            && paths.len() > start
                            && count.is_none_or(|n| n == (paths.len() - start) as u64);
                        break;
                    }
                    Ok(false) if self.transport == Transport::Web => break,
                    Ok(false) => (),
                    Err(error) => {
                        let temporary = error.chain().any(|e| {
                            e.downcast_ref::<io::Error>().is_some_and(|err| {
                                matches!(
                                    err.kind(),
                                    io::ErrorKind::ConnectionReset
                                        | io::ErrorKind::ConnectionAborted
                                        | io::ErrorKind::BrokenPipe
                                        | io::ErrorKind::UnexpectedEof
                                        | io::ErrorKind::TimedOut
                                        | io::ErrorKind::ConnectionRefused
                                        | io::ErrorKind::WouldBlock
                                        | io::ErrorKind::Other
                                )
                            }) || e
                                .downcast_ref::<reqwest::Error>()
                                .is_some_and(|e| e.is_connect() || e.is_timeout() || e.is_body())
                        });
                        failure = Some(error);
                        if !temporary {
                            break;
                        }
                    }
                }
            }
            complete &= ok;
            if ok && let Some(id) = uid {
                ready.insert(id.to_owned());
                if requested.is_none()
                    && inventory.len() > 1
                    && let Ok(mut snapshot) =
                        CachedStudy::shared(directory.clone(), paths[start..].to_vec(), study)
                {
                    snapshot.requested_series = Some(id.into());
                    snapshot.expected = count;
                    publish(snapshot);
                }
            }
        }
        progress.retry.store(0, Relaxed);
        progress.finish();
        if paths.is_empty() {
            if progress.cancelled() {
                bail!("{}", tr("Загрузка отменена", "Download cancelled"));
            }
            return Err(failure.unwrap_or_else(|| {
                anyhow::anyhow!(
                    "{}",
                    tr("Нет валидных объектов PACS", "No valid PACS objects")
                )
            }));
        }
        let mut cached = CachedStudy::shared(directory, paths, study)?;
        cached.requested_series = requested.map(str::to_owned);
        cached.expected = expected;
        cached.series_expected = counts;
        cached.ready = ready;
        cached.complete = complete
            && !progress.cancelled()
            && expected.is_none_or(|n| n == cached.raw_paths.len() as u64);
        Ok(cached)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};

    const STUDY: &str = "1.2.3.4.5";
    const FIRST: &str = "1.2.3.4.5.6";
    const SECOND: &str = "1.2.3.4.5.7";

    fn object(id: u32, series: &str) -> Vec<u8> {
        let mut dcm = dicom::tests::ct(id, id as f32, id, "1.2.3.50");
        dcm.put_str(dicom_core::Tag(0x20, 0xe), dicom_core::VR::UI, series);
        let mut buf = Vec::new();
        dcm.write_all(&mut buf).unwrap();
        buf
    }

    fn server(replies: Vec<(&'static str, Vec<u8>, u64)>) -> (Connection, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let job = thread::spawn(move || {
            for (mime, data, delay) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap() > 0 && !line.ends_with("\r\n\r\n") {}
                thread::sleep(Duration::from_millis(delay));
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    data.len() + usize::from(mime.starts_with("multipart"))
                );
                let _ = stream.write_all(&data);
            }
        });
        (
            Connection {
                url,
                transport: Transport::Web,
                name: "Synthetic".into(),
                ..Default::default()
            },
            job,
        )
    }

    #[test]
    fn slow_first_object_disconnect_retry_and_progressive_series() {
        let rows = serde_json::json!([
            {"0020000E":{"Value":[FIRST]},"00201209":{"Value":[1]}},
            {"0020000E":{"Value":[SECOND]},"00201209":{"Value":[2]}}
        ]);
        let a = object(1, FIRST);
        let b = object(2, SECOND);
        let c = object(3, SECOND);
        let broken = [b"--x\r\n\r\n".as_slice(), &b, b"\r\n--x\r\n\r\nbroken"].concat();
        let (connection, job) = server(vec![
            ("application/dicom+json", rows.to_string().into_bytes(), 0),
            ("application/dicom+json", b"[]".to_vec(), 0),
            ("application/dicom", a, 120),
            ("multipart/related; boundary=x", broken, 0),
            ("application/dicom", c, 0),
        ]);
        let root = tempfile::tempdir().unwrap();
        let mut ready = Vec::new();
        let cache = connection
            .download(
                STUDY,
                None,
                Some(3),
                root.path(),
                &PacsLog::default(),
                &DownloadProgress::default(),
                |s| {
                    assert!(s.load(None).is_ok());
                    ready.push(s.series[0].key.series.clone());
                },
            )
            .unwrap();
        assert_eq!(ready, [FIRST, SECOND]);
        assert!(cache.complete);
        assert_eq!(cache.raw_paths.len(), 3);
        job.join().unwrap();
    }

    #[test]
    fn duplicates_do_not_prove_completeness() {
        let a = object(1, FIRST);
        let data = [
            b"--x\r\n\r\n".as_slice(),
            &a,
            b"\r\n--x\r\n\r\n",
            &a,
            b"\r\n--x--\r\n",
        ]
        .concat();
        let (connection, job) = server(vec![("Multipart/related; boundary=x", data, 0)]);
        let root = tempfile::tempdir().unwrap();
        let cache = connection
            .download(
                STUDY,
                Some(FIRST),
                Some(2),
                root.path(),
                &PacsLog::default(),
                &DownloadProgress::default(),
                |_| {},
            )
            .unwrap();
        assert!(!cache.complete);
        assert_eq!(cache.raw_paths.len(), 1);
        assert!(cache.load(None).is_err());
        job.join().unwrap();
    }

    #[test]
    fn rejects_foreign_and_truncated_objects_even_after_http_success() {
        let mut truncated = object(2, FIRST);
        truncated.truncate(truncated.len() - 4);
        for data in [object(1, SECOND), truncated] {
            let (connection, job) = server(vec![("application/dicom", data, 0)]);
            let root = tempfile::tempdir().unwrap();
            assert!(
                connection
                    .download(
                        STUDY,
                        Some(FIRST),
                        Some(1),
                        root.path(),
                        &PacsLog::default(),
                        &DownloadProgress::default(),
                        |_| {}
                    )
                    .is_err()
            );
            job.join().unwrap();
        }
    }

    #[test]
    fn cancel_during_silent_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let connection = Connection {
            transport: Transport::Web,
            name: "Synthetic".into(),
            url: format!("http://{}", listener.local_addr().unwrap()),
            ..Default::default()
        };
        let root = tempfile::tempdir().unwrap();
        let progress = Arc::new(DownloadProgress::default());
        let stop = progress.clone();
        let (done, wait) = std::sync::mpsc::channel();
        let job = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream.read_exact(&mut [0u8; 4]).unwrap();
            stop.cancel();
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
        });
        assert!(
            connection
                .download(
                    STUDY,
                    Some(FIRST),
                    Some(1),
                    root.path(),
                    &PacsLog::default(),
                    &progress,
                    |_| {}
                )
                .is_err()
        );
        assert!(progress.cancelled());
        done.send(()).unwrap();
        job.join().unwrap();
    }
}

#[test]
#[ignore = "run tools/beta_scp.py on loopback first"]
fn beta_dimse() {
    for retrieval in [dimse::Retrieval::Get, dimse::Retrieval::Move] {
        let c = Connection {
            dimse: dimse::Settings {
                ip: "127.0.0.1".into(),
                server_port: "41112".into(),
                listener_port: "41113".into(),
                server_ae: "VOXELQA".into(),
                retrieval,
                ..Default::default()
            },
            ..Default::default()
        };
        let root = tempfile::tempdir().unwrap();
        let cache = c
            .download(
                "1.2.3.4.5",
                Some("1.2.3.4.5.6"),
                Some(2),
                root.path(),
                &PacsLog::default(),
                &DownloadProgress::default(),
                |_| {},
            )
            .unwrap();
        assert!(cache.complete);
        assert_eq!(cache.raw_paths.len(), 2);
    }
}
