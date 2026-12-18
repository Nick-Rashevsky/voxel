use super::*;
use std::time::Instant;

// Keep the multipart parser streaming. Cancelling drops the in-flight future and
// its connection, including when the peer hasn't sent any headers yet.
struct Body<'a> {
    runtime: tokio::runtime::Runtime,
    response: reqwest::Response,
    buffer: bytes::Bytes,
    progress: &'a DownloadProgress,
    deadline: Instant,
}

fn wait<T>(
    rt: &tokio::runtime::Runtime,
    progress: &DownloadProgress,
    deadline: Instant,
    task: impl std::future::Future<Output = reqwest::Result<T>>,
) -> io::Result<T> {
    rt.block_on(async {
        let mut task = std::pin::pin!(task);
        loop {
            if progress.cancelled() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(100), &mut task).await {
                return result.map_err(|e| io::Error::other(e.without_url()));
            }
        }
    })
}

impl Read for Body<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.buffer.is_empty() {
            let Some(data) = wait(
                &self.runtime,
                self.progress,
                self.deadline,
                self.response.chunk(),
            )?
            else {
                return Ok(0);
            };
            if !data.is_empty() {
                self.buffer = data;
                self.deadline = Instant::now() + Duration::from_secs(180);
            }
        }
        let count = out.len().min(self.buffer.len());
        out[..count].copy_from_slice(&self.buffer.split_to(count));
        Ok(count)
    }
}

pub(super) fn receive(
    url: Url,
    token: &str,
    directory: &Path,
    progress: &DownloadProgress,
    paths: &mut Vec<PathBuf>,
) -> Result<bool> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .redirect(Policy::none());
    if matches!(url.host(),Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(),Some(url::Host::Ipv6(ip)) if ip.is_loopback())
        || url.host_str() == Some("localhost")
    {
        builder = builder.no_proxy();
    }
    let mut request = builder.build()?.get(url).header(
        ACCEPT,
        "multipart/related; type=\"application/dicom\"; transfer-syntax=*, application/dicom",
    );
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    let deadline = Instant::now() + Duration::from_secs(300);
    let response = wait(&runtime, progress, deadline, request.send())?;
    let status = response.status();
    if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
        return Err(io::Error::other(format!("HTTP {status}")).into());
    }
    ensure!(status.is_success(), "HTTP {status}");
    let media: mime::Mime = response
        .headers()
        .get(CONTENT_TYPE)
        .context("Content-Type")?
        .to_str()?
        .parse()?;
    let body = Body {
        runtime,
        response,
        progress,
        deadline,
        buffer: Default::default(),
    };
    let before = progress.snapshot().received;
    let mut part = || {
        let path = directory.join(format!("{}.dcm", paths.len()));
        let file = File::create_new(&path)?;
        paths.push(path);
        Ok(TransferWriter::part_writer(BufWriter::new(file), progress))
    };
    let result = cache_response(body, media, &mut part);
    // Only the MIME parser's flush commits a part. Never index a truncated tail.
    paths.truncate(progress.snapshot().received.saturating_sub(before));
    result?;
    Ok(status != StatusCode::PARTIAL_CONTENT)
}
