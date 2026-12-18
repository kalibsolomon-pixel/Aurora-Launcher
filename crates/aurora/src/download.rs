//! Downloads release JARs into a cache addressed only by their verified SHA-256.
//!
//! A cached file is trusted only after its bytes are hashed again, and a damaged one is replaced only by a complete
//! verified download. Remote names never choose local paths.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::{Duration, SystemTime},
};

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use reqwest::StatusCode;
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::{
    Error, checked_directory, checked_metadata, github::ReleaseAsset, invalid, is_link, mutation_id,
    request_failure_cause,
};

/// Minimum known file size (2 MiB) to attempt optimistic parallel HTTP Range downloads.
pub const RANGE_DOWNLOAD_MIN_SIZE: u64 = 2 * 1024 * 1024;
/// Maximum concurrent Range streams per large file when downloads are unthrottled.
pub const RANGE_DOWNLOAD_CONCURRENCY: usize = 6;
const RANGE_CHUNK_MIN_SIZE: u64 = 512 * 1024;
const RANGE_CHUNK_MAX_SIZE: u64 = 2 * 1024 * 1024;
const MAX_REQUEST_ATTEMPTS: u32 = 3;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3);

/// Options governing [`stage_content`] and [`download_bytes`].
#[derive(Clone, Copy)]
pub struct DownloadOptions<'a> {
    /// Expected exact byte size, if known. Enables optimistic parallel Range requests
    /// when `>= RANGE_DOWNLOAD_MIN_SIZE` and bounds total downloaded bytes.
    pub expected_size: Option<u64>,
    /// Extra HTTP headers sent to requests targeting the original URL's host.
    pub headers: &'a [(&'static str, &'a str)],
    /// Overall network timeout, excluding local queues, pacing and writes.
    pub timeout: Option<Duration>,
    /// Enforce HTTPS (except loopback) on the initial URL and every redirect target.
    pub enforce_https: bool,
    /// Monotonic progress callback invoked with incremental downloaded bytes.
    pub on_progress: Option<&'a (dyn Fn(usize) + Send + Sync)>,
}

impl Default for DownloadOptions<'_> {
    fn default() -> Self {
        Self {
            expected_size: None,
            headers: &[],
            timeout: None,
            enforce_https: false,
            on_progress: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StreamDownloadError {
    #[error("{0}")]
    Reqwest(#[from] reqwest::Error),
    #[error("HTTP {0}")]
    HttpStatus(StatusCode),
    #[error("Download timed out")]
    Timeout,
    #[error("{0}")]
    InvalidUrl(String),
    #[error("Downloaded file size mismatch (expected {expected}, got {actual})")]
    SizeMismatch {
        expected: u64,
        actual: u64,
    },
    #[error("Writing download failed: {0}")]
    Write(#[from] std::io::Error),
}

/// One timeout for the whole file. Count overlapping network operations once,
/// excluding time queued for admission, paced reads and backpressure from disk.
#[derive(Default)]
struct NetworkTime {
    active: usize,
    started: Option<tokio::time::Instant>,
    elapsed: Duration,
}

struct Download<'a> {
    clients: &'a dyn crate::gameplay::DownloadClient,
    url: &'a str,
    options: DownloadOptions<'a>,
    gameplay: &'a crate::gameplay::Gameplay,
    time: Mutex<NetworkTime>,
}

struct ActiveRequest<'a>(&'a Mutex<NetworkTime>);

impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        let mut clock = self.0.lock().unwrap();
        clock.active -= 1;
        if clock.active == 0 {
            let start = clock.started.take().unwrap();
            clock.elapsed += start.elapsed();
        }
    }
}

struct Response<'a> {
    body: reqwest::Response,
    _permit: tokio::sync::SemaphorePermit<'a>,
}

impl Download<'_> {
    async fn network<T>(&self, future: impl Future<Output = T>) -> Result<T, StreamDownloadError> {
        let Some(budget) = self.options.timeout else {
            return Ok(future.await);
        };
        let deadline = {
            let mut clock = self.time.lock().unwrap();
            let remaining = budget.saturating_sub(clock.elapsed);
            if remaining.is_zero() {
                return Err(StreamDownloadError::Timeout);
            }
            clock.active += 1;
            *clock.started.get_or_insert_with(tokio::time::Instant::now) + remaining
        };
        let _active = ActiveRequest(&self.time);
        tokio::time::timeout_at(deadline, future).await.map_err(|_| StreamDownloadError::Timeout)
    }

    /// Reacquire on every attempt. A capped request must never queue behind its own permit.
    async fn open(
        &self,
        target: &str,
        range: Option<(u64, u64)>,
        attempts: &mut u32,
    ) -> Result<Response<'_>, StreamDownloadError> {
        loop {
            let url = if *attempts == 0 { target } else { self.url };
            *attempts += 1;
            let (permit, client) = self.gameplay.begin_request(self.clients).await;
            let mut req = client.get(url);
            if !self.options.headers.is_empty() {
                let original = url::Url::parse(self.url).ok();
                req = apply_host_headers(req, url, original.as_ref().and_then(|u| u.host_str()), self.options.headers);
            }
            if let Some((start, end)) = range {
                req = req.header(reqwest::header::RANGE, format!("bytes={start}-{end}"));
            }
            let delay = match self.network(req.send()).await? {
                Ok(body) => {
                    if self.options.enforce_https {
                        check_url(body.url().as_str())
                            .map_err(|err| StreamDownloadError::InvalidUrl(err.to_string()))?;
                    }
                    let status = body.status();
                    // Signed CDN redirects can expire between ranges. Refresh via the original URL.
                    let refresh = url != self.url
                        && matches!(
                            status,
                            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE
                        );
                    if *attempts >= MAX_REQUEST_ATTEMPTS || (!refresh && !is_retryable_status(status)) {
                        return Ok(Response { body, _permit: permit });
                    }
                    retry_delay(*attempts, Some(body.headers()))
                },
                Err(_) if *attempts < MAX_REQUEST_ATTEMPTS => retry_delay(*attempts, None),
                Err(err) => return Err(err.into()),
            };
            drop(permit);
            self.network(tokio::time::sleep(delay)).await?;
        }
    }

    async fn read(
        &self,
        mut response: Response<'_>,
        expected: Option<u64>,
        sink: &mut impl Sink,
    ) -> Result<(), StreamDownloadError> {
        let length = response.body.content_length();
        if let (Some(expected), Some(actual)) = (expected, length)
            && expected != actual
        {
            return Err(StreamDownloadError::SizeMismatch { expected, actual });
        }
        sink.begin(expected.or(length)).await?;
        let mut received = 0u64;
        while let Some(chunk) = self.network(response.body.chunk()).await?? {
            received += chunk.len() as u64;
            if let Some(expected) = expected
                && received > expected
            {
                return Err(StreamDownloadError::SizeMismatch {
                    expected,
                    actual: received,
                });
            }
            self.gameplay.pace(chunk.len()).await;
            sink.push(chunk).await?;
        }
        if let Some(expected) = expected
            && received != expected
        {
            return Err(StreamDownloadError::SizeMismatch {
                expected,
                actual: received,
            });
        }
        Ok(())
    }
}

fn parse_content_range(header: &str) -> Option<(u64, u64, u64)> {
    let spec = header.trim().strip_prefix("bytes ")?;
    let (range, total) = spec.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    let total = total.trim().parse::<u64>().ok()?;
    (start <= end && end < total).then_some((start, end, total))
}

fn retry_delay(attempt: u32, headers: Option<&reqwest::header::HeaderMap>) -> Duration {
    if let Some(secs) = headers
        .and_then(|h| h.get(reqwest::header::RETRY_AFTER))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(secs).min(MAX_RETRY_AFTER);
    }
    Duration::from_millis(150 * u64::from(attempt) * u64::from(attempt))
}

fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

fn apply_host_headers(
    mut builder: reqwest::RequestBuilder,
    target_url: &str,
    origin_host: Option<&str>,
    headers: &[(&'static str, &str)],
) -> reqwest::RequestBuilder {
    if headers.is_empty() {
        return builder;
    }
    let same_host = match (origin_host, url::Url::parse(target_url).ok().as_ref().and_then(|u| u.host_str())) {
        (Some(orig), Some(target)) => orig.eq_ignore_ascii_case(target),
        _ => false,
    };
    if same_host {
        for &(name, value) in headers {
            builder = builder.header(name, value);
        }
    }
    builder
}

/// Every destination can be restarted from byte zero. Never splice a full response
/// into previously emitted ranges, even when the server stops supporting ranges.
trait Sink {
    async fn begin(&mut self, size: Option<u64>) -> Result<(), StreamDownloadError>;
    async fn push(&mut self, chunk: Bytes) -> Result<(), StreamDownloadError>;
}

#[derive(Default)]
struct Memory {
    first: Option<Bytes>,
    buffer: BytesMut,
    capacity: usize,
}

impl Memory {
    fn finish(self) -> Bytes {
        self.first.unwrap_or_else(|| self.buffer.freeze())
    }
}

impl Sink for Memory {
    async fn begin(&mut self, size: Option<u64>) -> Result<(), StreamDownloadError> {
        *self = Self {
            capacity: size.unwrap_or(0).min(256 * 1024 * 1024) as usize,
            ..Self::default()
        };
        Ok(())
    }

    async fn push(&mut self, chunk: Bytes) -> Result<(), StreamDownloadError> {
        if let Some(first) = self.first.take() {
            self.buffer.reserve(self.capacity.max(first.len() + chunk.len()));
            self.buffer.extend_from_slice(&first);
        } else if self.buffer.is_empty() {
            self.first = Some(chunk);
            return Ok(());
        }
        self.buffer.extend_from_slice(&chunk);
        Ok(())
    }
}

type Writer<H> = (std::io::BufWriter<std::fs::File>, StagedDownload, H);

/// Pipeline one batch at a time. The job owns the partial while hashing and writing;
/// waiting for network data (including a whole match) consumes no blocking worker.
struct FileSink<H> {
    path: PathBuf,
    writer: Option<tokio::task::JoinHandle<std::io::Result<Writer<H>>>>,
    update: fn(&mut H, &[u8]),
    pending: Vec<Bytes>,
    buffered: usize,
}

impl<H: Default + Send + 'static> FileSink<H> {
    fn new(path: PathBuf, update: fn(&mut H, &[u8])) -> Self {
        Self {
            path,
            writer: None,
            update,
            pending: Vec::new(),
            buffered: 0,
        }
    }

    async fn take_writer(&mut self) -> std::io::Result<Writer<H>> {
        self.writer
            .take()
            .expect("file opened before writing")
            .await
            .map_err(std::io::Error::other)?
    }

    async fn submit(&mut self, sync: bool) -> std::io::Result<()> {
        let (mut writer, staged, mut hash) = self.take_writer().await?;
        let batch = std::mem::take(&mut self.pending);
        let update = self.update;
        self.buffered = 0;
        self.writer = Some(tokio::task::spawn_blocking(move || {
            for chunk in batch {
                update(&mut hash, &chunk);
                writer.write_all(&chunk)?;
            }
            writer.flush()?;
            if sync {
                writer.get_ref().sync_all()?;
            }
            Ok((writer, staged, hash))
        }));
        Ok(())
    }

    async fn finish(mut self, sync: bool) -> Result<(StagedDownload, H), StreamDownloadError> {
        if self.buffered != 0 || sync {
            self.submit(sync).await?;
        }
        let (writer, staged, hash) = self.take_writer().await?;
        drop(writer);
        Ok((staged, hash))
    }
}

impl<H: Default + Send + 'static> Sink for FileSink<H> {
    async fn begin(&mut self, _: Option<u64>) -> Result<(), StreamDownloadError> {
        self.pending.clear();
        self.buffered = 0;
        let path = self.path.clone();
        // Join a previous attempt before reopening the same path. Never let a
        // detached writer race cleanup or mix two representations of the file.
        let old = if self.writer.is_some() {
            Some(self.take_writer().await?)
        } else {
            None
        };
        self.writer = Some(tokio::task::spawn_blocking(move || {
            drop(old);
            let (staged, file) = StagedDownload::create(path)?;
            Ok((std::io::BufWriter::with_capacity(256 * 1024, file), staged, H::default()))
        }));
        Ok(())
    }

    async fn push(&mut self, chunk: Bytes) -> Result<(), StreamDownloadError> {
        self.buffered += chunk.len();
        self.pending.push(chunk);
        if self.buffered >= 256 * 1024 {
            self.submit(false).await?;
        }
        Ok(())
    }
}

struct Progress<'a, S> {
    sink: &'a mut S,
    callback: Option<&'a (dyn Fn(usize) + Send + Sync)>,
    received: usize,
    reported: usize,
}

impl<S: Sink> Sink for Progress<'_, S> {
    async fn begin(&mut self, size: Option<u64>) -> Result<(), StreamDownloadError> {
        self.received = 0;
        self.sink.begin(size).await
    }

    async fn push(&mut self, chunk: Bytes) -> Result<(), StreamDownloadError> {
        self.received += chunk.len();
        self.sink.push(chunk).await?;
        if self.received > self.reported {
            if let Some(cb) = self.callback {
                cb(self.received - self.reported);
            }
            self.reported = self.received;
        }
        Ok(())
    }
}

fn matches_range(body: &reqwest::Response, start: u64, end: u64, total: u64) -> bool {
    body.headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range)
        == Some((start, end, total))
}

struct Ranges {
    target: String,
    etag: Option<reqwest::header::HeaderValue>,
    total: u64,
    chunk_size: u64,
}

impl Download<'_> {
    /// None means the server cannot safely supply consistent ranges. The caller
    /// drops all outstanding requests before attempting one clean full download.
    async fn piece(
        &self,
        plan: &Ranges,
        index: u64,
        first: Option<Response<'_>>,
    ) -> Result<Option<Bytes>, StreamDownloadError> {
        let start = index * plan.chunk_size;
        let end = start.saturating_add(plan.chunk_size - 1).min(plan.total - 1);
        let mut attempts = 0;
        let mut first = first;
        loop {
            let response = if let Some(probe) = first.take() {
                attempts = 1;
                probe
            } else {
                self.open(&plan.target, Some((start, end)), &mut attempts).await?
            };
            match response.body.status() {
                StatusCode::PARTIAL_CONTENT => {},
                StatusCode::OK
                | StatusCode::RANGE_NOT_SATISFIABLE
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_IMPLEMENTED => return Ok(None),
                status => return Err(StreamDownloadError::HttpStatus(status)),
            }
            if !matches_range(&response.body, start, end, plan.total)
                || response.body.headers().get(reqwest::header::ETAG) != plan.etag.as_ref()
            {
                return Ok(None);
            }
            let mut memory = Memory::default();
            match self.read(response, Some(end - start + 1), &mut memory).await {
                Ok(()) => return Ok(Some(memory.finish())),
                Err(StreamDownloadError::Reqwest(_) | StreamDownloadError::SizeMismatch { .. })
                    if attempts < MAX_REQUEST_ATTEMPTS =>
                {
                    self.network(tokio::time::sleep(retry_delay(attempts, None))).await?;
                },
                Err(err) => return Err(err),
            }
        }
    }

    async fn ranges(&self, total: u64, sink: &mut impl Sink) -> Result<bool, StreamDownloadError> {
        // Reserve wider fan-out for a large transfer with room in the shared budget.
        let width = if total < 12 * 1024 * 1024 {
            3
        } else if self.gameplay.spare_download_capacity() {
            RANGE_DOWNLOAD_CONCURRENCY
        } else {
            4
        };
        let chunk_size = (total / (width as u64 * 2)).clamp(RANGE_CHUNK_MIN_SIZE, RANGE_CHUNK_MAX_SIZE);
        let mut attempts = 0;
        let probe = self.open(self.url, Some((0, chunk_size - 1)), &mut attempts).await?;
        match probe.body.status() {
            StatusCode::OK => {
                // Some CDNs ignore Range. Reuse the full response without an extra RTT.
                self.read(probe, Some(total), sink).await?;
                return Ok(true);
            },
            StatusCode::PARTIAL_CONTENT => {},
            StatusCode::RANGE_NOT_SATISFIABLE | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => {
                return Ok(false);
            },
            status => return Err(StreamDownloadError::HttpStatus(status)),
        }
        if !matches_range(&probe.body, 0, chunk_size - 1, total) {
            return Ok(false);
        }
        let plan = Ranges {
            target: probe.body.url().to_string(),
            etag: probe.body.headers().get(reqwest::header::ETAG).cloned(),
            total,
            chunk_size,
        };
        sink.begin(Some(total)).await?;
        let mut first = Some(probe);
        // Ordered buffering limits both active requests and out-of-order chunks.
        let mut pieces = futures::stream::iter(0..total.div_ceil(chunk_size))
            .map(|index| self.piece(&plan, index, first.take()))
            .buffered(width);
        while let Some(piece) = pieces.next().await {
            let Some(chunk) = piece? else {
                return Ok(false);
            };
            sink.push(chunk).await?;
        }
        Ok(true)
    }
}

async fn stream_download(
    clients: &dyn crate::gameplay::DownloadClient,
    url: &str,
    options: DownloadOptions<'_>,
    gameplay: &crate::gameplay::Gameplay,
    sink: &mut impl Sink,
) -> Result<(), StreamDownloadError> {
    if options.enforce_https {
        check_url(url).map_err(|err| StreamDownloadError::InvalidUrl(err.to_string()))?;
    }
    let download = Download {
        clients,
        url,
        options,
        gameplay,
        time: Mutex::default(),
    };
    let mut sink = Progress {
        sink,
        callback: options.on_progress,
        received: 0,
        reported: 0,
    };
    let _file;
    if let Some(total) = options.expected_size.filter(|&n| n >= RANGE_DOWNLOAD_MIN_SIZE) {
        _file = gameplay.begin_large_file().await;
        if !gameplay.downloads_limited() && !gameplay.quiet() && download.ranges(total, &mut sink).await? {
            return Ok(());
        }
    }
    let mut attempts = 0;
    loop {
        let response = download.open(url, None, &mut attempts).await?;
        if !response.body.status().is_success() || response.body.status() == StatusCode::PARTIAL_CONTENT {
            return Err(StreamDownloadError::HttpStatus(response.body.status()));
        }
        match download.read(response, options.expected_size, &mut sink).await {
            Err(StreamDownloadError::Reqwest(_)) if attempts < MAX_REQUEST_ATTEMPTS => {
                download.network(tokio::time::sleep(retry_delay(attempts, None))).await?;
            },
            result => return result,
        }
    }
}

/// Download a verified-size resource into memory. Callers still verify its hash.
pub async fn download_bytes(
    clients: &dyn crate::gameplay::DownloadClient,
    url: &str,
    options: DownloadOptions<'_>,
    gameplay: &crate::gameplay::Gameplay,
) -> Result<Bytes, StreamDownloadError> {
    let mut memory = Memory::default();
    stream_download(clients, url, options, gameplay, &mut memory).await?;
    Ok(memory.finish())
}

/// Stage a content file and return its SHA-1 for verification before publication.
pub async fn stage_content(
    clients: &dyn crate::gameplay::DownloadClient,
    url: &str,
    options: DownloadOptions<'_>,
    gameplay: &crate::gameplay::Gameplay,
    partial: PathBuf,
) -> Result<(StagedDownload, [u8; 20]), StreamDownloadError> {
    let mut sink = FileSink::<Sha1>::new(partial, |hash, bytes| hash.update(bytes));
    stream_download(clients, url, options, gameplay, &mut sink).await?;
    let (staged, hash) = sink.finish(false).await?;
    Ok((staged, hash.finalize().into()))
}

static CACHE_OPERATIONS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The blocking writer owns the partial until verification succeeds. A dropped download
/// future cannot race a still-open file or leave a detached writer to publish the result.
pub struct StagedDownload {
    partial: Option<PathBuf>,
}

impl StagedDownload {
    pub fn create(path: PathBuf) -> std::io::Result<(Self, std::fs::File)> {
        if path.extension().is_none_or(|ext| ext != "part") {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        checked_metadata(&path)?;
        let file = std::fs::File::create_new(&path)?;
        Ok((Self { partial: Some(path) }, file))
    }

    /// Only the request owner can publish the verified file, in the same cache directory.
    pub fn publish(mut self, target: &Path) -> std::io::Result<()> {
        let path = self.partial.as_deref().unwrap();
        if path.parent() != target.parent() || !checked_metadata(path)?.is_some_and(|m| m.is_file()) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        checked_metadata(target)?;
        std::fs::rename(path, target)?;
        self.partial = None;
        Ok(())
    }
}

impl Drop for StagedDownload {
    fn drop(&mut self) {
        if let Some(path) = self.partial.take()
            && matches!(checked_metadata(&path), Ok(Some(meta)) if meta.is_file())
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// One async lock per digest, so concurrent acquisitions of the same JAR download it once.
static DIGEST_LOCKS: LazyLock<Mutex<HashMap<[u8; 32], Weak<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

fn digest_lock(digest: [u8; 32]) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = DIGEST_LOCKS.lock().unwrap();
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&digest).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert(digest, Arc::downgrade(&lock));
    lock
}

#[derive(Debug)]
struct ActiveDownload {
    target: PathBuf,
    partial: PathBuf,
}

impl ActiveDownload {
    fn new(target: PathBuf, partial: PathBuf) -> Self {
        CACHE_OPERATIONS.lock().unwrap().extend([target.clone(), partial.clone()]);
        Self { target, partial }
    }
}

impl Drop for ActiveDownload {
    fn drop(&mut self) {
        let mut active = CACHE_OPERATIONS.lock().unwrap();
        for path in [&self.target, &self.partial] {
            if let Some(index) = active.iter().position(|current| current == path) {
                active.swap_remove(index);
            }
        }
    }
}

fn cache_digest(name: &str) -> Option<[u8; 32]> {
    let mut digest = [0u8; 32];
    hex::decode_to_slice(name, &mut digest).ok()?;
    Some(digest)
}

fn partial_digest(name: &str) -> Option<[u8; 32]> {
    let (digest, nonce) = name.strip_prefix('.')?.strip_suffix(".part")?.split_once('-')?;
    let parts: Vec<_> = nonce.split('-').collect();
    // Older releases used PID-counter, current downloads use PID-time-counter.
    if !(2..=3).contains(&parts.len()) || !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    cache_digest(digest)
}

#[derive(Clone, Debug)]
pub struct VerifiedJar {
    pub path: PathBuf,
    pub sha256: [u8; 32],
    /// The SHA-1 of the same verified bytes, which Pandora's content library uses as its key.
    pub sha1: [u8; 20],
    pub size: u64,
    _active: Arc<ActiveDownload>,
}

impl PartialEq for VerifiedJar {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.sha256 == other.sha256 && self.sha1 == other.sha1 && self.size == other.size
    }
}

impl Eq for VerifiedJar {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub removed_files: usize,
    pub freed_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct JarCache {
    dir: PathBuf,
    gameplay: Arc<crate::gameplay::Gameplay>,
}

impl JarCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            gameplay: Arc::default(),
        }
    }

    pub fn with_gameplay(mut self, gameplay: Arc<crate::gameplay::Gameplay>) -> Self {
        self.gameplay = gameplay;
        self
    }

    /// Removes stale `.part` temp files and old unreferenced cached JARs while preserving anything in `keep_hashes`.
    ///
    /// Keeps up to `max_unreferenced_jars` newest unreferenced JARs younger than `max_age`. Never follows symlinks
    /// and never touches files that do not match the cache naming convention (`<64-hex>.jar` or `.<64-hex>-*.part`).
    pub fn prune(
        &self,
        keep_hashes: &HashSet<[u8; 32]>,
        max_unreferenced_jars: usize,
        max_age: Duration,
    ) -> PruneReport {
        let mut report = PruneReport::default();
        if !self.dir.ends_with(Path::new("aurora").join("jars")) || !matches!(checked_directory(&self.dir), Ok(true)) {
            return report;
        }
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return report;
        };
        let now = SystemTime::now();
        let stale_part_age = Duration::from_secs(60 * 60);
        let mut unreferenced: Vec<(PathBuf, SystemTime, u64)> = Vec::new();

        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() || is_link(&meta) {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
            let len = meta.len();

            if let Some(digest) = partial_digest(name) {
                if age >= stale_part_age && !keep_hashes.contains(&digest) && remove_inactive(&path) {
                    report.removed_files += 1;
                    report.freed_bytes += len;
                }
                continue;
            }

            let Some(digest) = name.strip_suffix(".jar").and_then(cache_digest) else {
                continue;
            };
            if keep_hashes.contains(&digest) {
                continue;
            }
            unreferenced.push((path, modified, len));
        }

        // Newest unreferenced JARs first so we keep the most recent ones up to `max_unreferenced_jars`.
        unreferenced.sort_by(|a, b| b.1.cmp(&a.1));
        for (index, (path, modified, len)) in unreferenced.into_iter().enumerate() {
            let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
            if index >= max_unreferenced_jars || age >= max_age {
                if remove_inactive(&path) {
                    report.removed_files += 1;
                    report.freed_bytes += len;
                }
            }
        }

        report
    }

    /// Returns the verified JAR for `asset`, downloading it when the cache has no intact copy.
    pub async fn acquire(
        &self,
        client: &dyn crate::gameplay::DownloadClient,
        asset: &ReleaseAsset,
    ) -> Result<VerifiedJar, Error> {
        // A concurrent acquisition of the same JAR finishes first; this one then reuses its verified copy.
        let digest_lock = digest_lock(asset.sha256);
        let _same_digest = digest_lock.lock().await;
        if !checked_directory(&self.dir)? {
            std::fs::create_dir_all(&self.dir)?;
            checked_directory(&self.dir)?;
        }
        let digest = hex::encode(asset.sha256);
        let target = self.dir.join(format!("{digest}.jar"));
        let partial = self.dir.join(format!(".{digest}-{}.part", mutation_id()));
        let active = Arc::new(ActiveDownload::new(target.clone(), partial.clone()));
        let sha1 = if let Some(sha1) = verify_file(&target, asset, &self.gameplay).await? {
            sha1
        } else {
            let (staged, sha1) = download(client, asset, &partial, &self.gameplay).await?;
            if let Err(error) = staged.publish(&target) {
                // Another acquisition may have completed the same object first.
                verify_file(&target, asset, &self.gameplay).await?.ok_or(error)?
            } else {
                sha1
            }
        };
        Ok(VerifiedJar {
            path: target,
            sha256: asset.sha256,
            sha1,
            size: asset.size,
            _active: active,
        })
    }
}

/// Removes a cache file unless an acquisition is using it. The operations lock is held only for this one
/// check and removal, never across the directory scan.
fn remove_inactive(path: &Path) -> bool {
    let active = CACHE_OPERATIONS.lock().unwrap();
    !active.iter().any(|current| current == path) && std::fs::remove_file(path).is_ok()
}

/// Hashes an existing cache object. Missing or damaged objects require a verified replacement.
async fn verify_file(
    path: &Path,
    asset: &ReleaseAsset,
    gameplay: &crate::gameplay::Gameplay,
) -> Result<Option<[u8; 20]>, Error> {
    let path = path.to_owned();
    let expected = asset.clone();
    let verify = move |_| -> Result<Option<[u8; 20]>, Error> {
        let Some(meta) = checked_metadata(&path)? else {
            return Ok(None);
        };
        if !meta.is_file() {
            return Err(invalid("The cached JAR path is not a regular file"));
        }
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut hashes = Hashes::default();
        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hashes.update(&buffer[..read]);
            if hashes.size > expected.size {
                break;
            }
        }
        drop(file);
        match hashes.finish(&expected) {
            Ok(sha1) => Ok(Some(sha1)),
            Err(_) => {
                log::warn!("Replacing a damaged cached {}", expected.file_name);
                Ok(None)
            },
        }
    };
    gameplay
        .run_file_work(verify)
        .await
        .map_err(|_| invalid("Verifying a cached JAR failed"))?
}

async fn download(
    clients: &dyn crate::gameplay::DownloadClient,
    asset: &ReleaseAsset,
    partial: &Path,
    gameplay: &crate::gameplay::Gameplay,
) -> Result<(StagedDownload, [u8; 20]), Error> {
    let options = DownloadOptions {
        expected_size: Some(asset.size),
        timeout: Some(Duration::from_secs(300)),
        enforce_https: true,
        ..Default::default()
    };
    let mut sink = FileSink::new(partial.to_path_buf(), Hashes::update);
    stream_download(clients, &asset.url, options, gameplay, &mut sink)
        .await
        .map_err(|e| map_download_error(asset, e))?;
    let (staged, hashes) = sink.finish(true).await.map_err(|e| map_download_error(asset, e))?;
    Ok((staged, hashes.finish(asset)?))
}

fn map_download_error(asset: &ReleaseAsset, error: StreamDownloadError) -> Error {
    match error {
        StreamDownloadError::Reqwest(err) => download_error(asset, &err),
        StreamDownloadError::HttpStatus(status) => {
            Error::Unavailable(format!("Downloading {} failed with HTTP {}", asset.file_name, status.as_u16()))
        },
        StreamDownloadError::Timeout => Error::Unavailable(format!("Downloading {} timed out", asset.file_name)),
        StreamDownloadError::InvalidUrl(msg) => invalid(msg),
        StreamDownloadError::SizeMismatch { .. } => {
            invalid(format!("{} does not have its published size", asset.file_name))
        },
        StreamDownloadError::Write(err) => err.into(),
    }
}

fn download_error(asset: &ReleaseAsset, error: &reqwest::Error) -> Error {
    log::warn!("Could not download {}: {error}", asset.file_name);
    Error::Unavailable(format!("Could not download {}: {}", asset.file_name, request_failure_cause(error)))
}

/// Production downloads are HTTPS; cleartext HTTP is accepted only for loopback test servers.
fn check_url(raw: &str) -> Result<(), Error> {
    let url = url::Url::parse(raw).map_err(|_| invalid("The download URL is invalid"))?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if url.scheme() == "https" || (url.scheme() == "http" && loopback) {
        Ok(())
    } else {
        Err(invalid("Downloads must use HTTPS"))
    }
}

#[derive(Default)]
struct Hashes {
    sha256: Sha256,
    sha1: Sha1,
    size: u64,
}

impl Hashes {
    fn update(&mut self, bytes: &[u8]) {
        self.sha256.update(bytes);
        self.sha1.update(bytes);
        self.size += bytes.len() as u64;
    }

    fn finish(self, expected: &ReleaseAsset) -> Result<[u8; 20], Error> {
        let sha256: [u8; 32] = self.sha256.finalize().into();
        if self.size != expected.size || sha256 != expected.sha256 {
            return Err(invalid(format!("{} does not match GitHub's published SHA-256", expected.file_name)));
        }
        Ok(self.sha1.finalize().into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io::BufRead,
        net::TcpListener,
        sync::{Arc, atomic::Ordering},
    };

    use super::*;

    /// A loopback HTTP server answering `GET <path>` from a fixed route table; returns its base URL.
    pub(crate) fn serve(routes: Vec<(String, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes = Arc::new(routes);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let routes = routes.clone();
                std::thread::spawn(move || {
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut request_line = String::new();
                    reader.read_line(&mut request_line).unwrap();
                    let path = request_line.split(' ').nth(1).unwrap_or("").to_owned();
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap() <= 2 {
                            break;
                        }
                    }
                    let body = routes.iter().find(|(route, _)| *route == path).map(|(_, body)| body.clone());
                    let (status, body) = match body {
                        Some(body) => ("200 OK", body),
                        None => ("404 Not Found", Vec::new()),
                    };
                    let head =
                        format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    _ = stream.write_all(head.as_bytes());
                    _ = stream.write_all(&body);
                });
            }
        });
        base
    }

    pub(crate) fn asset_for(url: String, bytes: &[u8]) -> ReleaseAsset {
        ReleaseAsset {
            file_name: "aurora-3.10.0-mc26.3.jar".into(),
            minecraft: Some("26.3".into()),
            url,
            sha256: Sha256::digest(bytes).into(),
            size: bytes.len() as u64,
        }
    }

    pub(crate) fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("aurora-crate-test-{}-{name}", mutation_id()))
    }

    #[tokio::test]
    async fn downloads_verifies_and_reuses_intact_objects() {
        let bytes = b"verified jar bytes".to_vec();
        let base = serve(vec![("/a.jar".into(), bytes.clone())]);
        let root = temp_dir("download");
        let dir = root.join("aurora").join("jars");
        let cache = JarCache::new(&dir);
        let asset = asset_for(format!("{base}/a.jar"), &bytes);
        let client = reqwest::Client::new();

        let verified = cache.acquire(&client, &asset).await.unwrap();
        assert_eq!(std::fs::read(&verified.path).unwrap(), bytes);
        assert_eq!(verified.sha1, <[u8; 20]>::from(Sha1::digest(&bytes)));
        assert_eq!(
            verified.path.file_name().unwrap().to_str().unwrap(),
            format!("{}.jar", hex::encode(asset.sha256))
        );

        // A damaged object is discarded and fully reacquired; an intact one is reused.
        std::fs::write(&verified.path, b"tampered").unwrap();
        let again = cache.acquire(&client, &asset).await.unwrap();
        assert_eq!(std::fs::read(&again.path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(cache.prune(&HashSet::new(), 0, Duration::ZERO).removed_files, 0);
        drop((verified, again));
        assert_eq!(cache.prune(&HashSet::new(), 0, Duration::ZERO).removed_files, 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn paced_download_verifies_bytes_and_cache_hits_bypass_the_transfer_queue() {
        use crate::gameplay::{Gameplay, Limits};

        let bytes = vec![42; 25_000];
        let base = serve(vec![("/paced.jar".into(), bytes.clone())]);
        let dir = temp_dir("paced");
        let gameplay = Arc::new(Gameplay::default());
        gameplay.set_limits(Limits {
            quiet_launcher: true,
            download_kbps: std::num::NonZeroU32::new(250),
            ..Limits::default()
        });
        let cache = JarCache::new(&dir).with_gameplay(gameplay.clone());
        let asset = asset_for(format!("{base}/paced.jar"), &bytes);
        let client = reqwest::Client::new();
        let start = std::time::Instant::now();
        let jar = cache.acquire(&client, &asset).await.unwrap();
        assert!(start.elapsed() >= Duration::from_millis(785));
        assert_eq!(std::fs::read(&jar.path).unwrap(), bytes);

        let _occupied = gameplay.begin_download().await;
        gameplay.set_limits(Limits {
            quiet_launcher: true,
            pause_new_downloads: true,
            download_kbps: std::num::NonZeroU32::new(250),
            ..Limits::default()
        });
        let hit = tokio::time::timeout(Duration::from_secs(2), cache.acquire(&client, &asset))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(jar, hit);
        drop((jar, hit));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn staging_never_claims_existing_files_or_publishes_outside_its_directory() {
        let root = temp_dir("stage");
        let cache = root.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let partial = cache.join("entry.part");
        let (staged, file) = StagedDownload::create(partial.clone()).unwrap();
        drop(file);
        assert!(StagedDownload::create(partial.clone()).is_err());
        assert!(partial.exists());
        assert!(staged.publish(&root.join("other.jar")).is_err());
        assert!(!partial.exists());
        assert!(!root.join("other.jar").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn cancelling_a_paced_jar_removes_the_partial_and_releases_the_queue() {
        let bytes = vec![17; 100_000];
        let base = serve(vec![("/cancel.jar".into(), bytes.clone())]);
        let dir = temp_dir("cancel-paced");
        let gameplay = Arc::new(crate::gameplay::Gameplay::default());
        gameplay.set_limits(crate::gameplay::Limits {
            download_kbps: std::num::NonZeroU32::new(250),
            ..Default::default()
        });
        let cache = JarCache::new(&dir).with_gameplay(gameplay.clone());
        let asset = asset_for(format!("{base}/cancel.jar"), &bytes);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let partial = || std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_some());
        let request = tokio::spawn(async move { cache.acquire(&client, &asset).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !partial() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        let _next = tokio::time::timeout(Duration::from_secs(1), gameplay.begin_download()).await.unwrap();
        let removed = tokio::time::timeout(Duration::from_secs(2), async {
            while partial() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(removed.is_ok(), "cancelled download left a partial JAR");
    }

    #[tokio::test]
    async fn rejects_wrong_bytes_and_leaves_nothing_behind() {
        let base = serve(vec![("/a.jar".into(), b"unexpected".to_vec())]);
        let dir = temp_dir("mismatch");
        let cache = JarCache::new(&dir);
        let mut asset = asset_for(format!("{base}/a.jar"), b"expected!!");
        let client = reqwest::Client::new();
        assert!(cache.acquire(&client, &asset).await.is_err());
        asset.size = 3;
        assert!(cache.acquire(&client, &asset).await.is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn concurrent_acquisitions_share_one_download_and_failures_name_their_cause() {
        let bytes = b"shared jar bytes".to_vec();
        let base = serve(vec![("/a.jar".into(), bytes.clone())]);
        let dir = temp_dir("concurrent");
        let cache = JarCache::new(&dir);
        let asset = asset_for(format!("{base}/a.jar"), &bytes);
        let client = reqwest::Client::new();
        let (first, second) = tokio::join!(cache.acquire(&client, &asset), cache.acquire(&client, &asset));
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(first, second);
        assert_eq!(std::fs::read(&first.path).unwrap(), bytes);
        drop((first, second));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        // A closed loopback port reports that the server could not be reached.
        let closed_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let unreachable = asset_for(format!("http://127.0.0.1:{closed_port}/b.jar"), b"other");
        let error = cache.acquire(&client, &unreachable).await.unwrap_err().to_string();
        assert!(error.contains("could not be reached"), "{error}");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_https_or_loopback_http() {
        assert!(check_url("https://github.com/a.jar").is_ok());
        assert!(check_url("http://127.0.0.1:8080/a.jar").is_ok());
        assert!(check_url("http://github.com/a.jar").is_err());
        assert!(check_url("file:///C:/a.jar").is_err());
    }

    #[test]
    fn prunes_excess_unreferenced_jars_while_keeping_referenced_and_foreign_files() {
        let root = temp_dir("prune");
        let dir = root.join("aurora").join("jars");
        std::fs::create_dir_all(&dir).unwrap();
        let cache = JarCache::new(&dir);

        let keep_hash: [u8; 32] = Sha256::digest(b"keep-me").into();
        let extra1: [u8; 32] = Sha256::digest(b"extra-1").into();
        let extra2: [u8; 32] = Sha256::digest(b"extra-2").into();
        let extra3: [u8; 32] = Sha256::digest(b"extra-3").into();

        let keep_path = dir.join(format!("{}.jar", hex::encode(keep_hash)));
        let extra1_path = dir.join(format!("{}.jar", hex::encode(extra1)));
        let extra2_path = dir.join(format!("{}.jar", hex::encode(extra2)));
        let extra3_path = dir.join(format!("{}.jar", hex::encode(extra3)));
        let foreign = dir.join("readme.txt");
        let foreign_part = dir.join(".foreign.part");
        let active_part = dir.join(format!(".{}-1-0.part", hex::encode(extra1)));

        std::fs::write(&keep_path, b"keep-me").unwrap();
        std::fs::write(&extra1_path, b"extra-1").unwrap();
        std::fs::write(&extra2_path, b"extra-2").unwrap();
        std::fs::write(&extra3_path, b"extra-3").unwrap();
        std::fs::write(&foreign, b"do not touch").unwrap();
        std::fs::write(&foreign_part, b"do not touch").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&foreign_part)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        std::fs::write(&active_part, b"in-flight").unwrap();

        let mut keep = HashSet::new();
        keep.insert(keep_hash);

        let report = cache.prune(&keep, 1, Duration::from_secs(3600));
        assert_eq!(report.removed_files, 2);
        assert_eq!(report.freed_bytes, 14);
        assert!(keep_path.exists());
        assert!(foreign.exists());
        assert!(foreign_part.exists());
        assert!(active_part.exists());

        let remaining_extras = [&extra1_path, &extra2_path, &extra3_path].into_iter().filter(|p| p.exists()).count();
        assert_eq!(remaining_extras, 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn paused_queue_does_not_consume_the_request_timeout() {
        let base = serve(vec![("/queued".into(), b"ok".to_vec())]);
        let url = format!("{base}/queued");
        let mode = crate::gameplay::Gameplay::default();
        mode.set_limits(crate::gameplay::Limits {
            pause_new_downloads: true,
            ..Default::default()
        });
        let options = DownloadOptions {
            timeout: Some(Duration::from_millis(150)),
            ..Default::default()
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut request = std::pin::pin!(download_bytes(&client, &url, options, &mode));
        assert!(tokio::time::timeout(Duration::from_millis(300), &mut request).await.is_err());
        mode.set_limits(Default::default());
        assert_eq!(request.await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn active_network_still_times_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/stall", listener.local_addr().unwrap());
        let mode = crate::gameplay::Gameplay::default();
        let options = DownloadOptions {
            timeout: Some(Duration::from_millis(100)),
            ..Default::default()
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut request = std::pin::pin!(download_bytes(&client, &url, options, &mode));
        let _socket = tokio::select! {
            connection = listener.accept()=>connection.unwrap(),
            result = &mut request=>panic!("unexpected result {result:?}"),
        };
        assert!(matches!(request.await, Err(StreamDownloadError::Timeout)));
    }

    #[tokio::test]
    async fn after_play_blocks_follow_up_ranges_and_safe_restart_replaces_the_partial() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/artifact", listener.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mode = crate::gameplay::Gameplay::default();
        let total = RANGE_DOWNLOAD_MIN_SIZE as usize;
        let first_len = RANGE_CHUNK_MIN_SIZE as usize;
        let received = AtomicUsize::new(0);
        let progress = |n| {
            received.fetch_add(n, Ordering::Relaxed);
        };
        let options = DownloadOptions {
            expected_size: Some(total as u64),
            on_progress: Some(&progress),
            ..Default::default()
        };
        let root = temp_dir("range-restart");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("stage.part");
        let payload = vec![42; total];

        let server = async {
            let (mut probe, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut probe).lines();
            let mut range = false;
            while let Some(line) = lines.next_line().await.unwrap() {
                if line.is_empty() {
                    break;
                }
                if line.to_lowercase() == format!("range: bytes=0-{}", first_len - 1) {
                    range = true;
                }
            }
            assert!(range);
            mode.set_limits(crate::gameplay::Limits {
                pause_new_downloads: true,
                quiet_launcher: true,
                ..Default::default()
            });
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{total}\r\nContent-Length: {first_len}\r\nConnection: close\r\n\r\n",
                first_len - 1
            );
            probe.write_all(header.as_bytes()).await.unwrap();
            probe.write_all(&vec![7; first_len]).await.unwrap();
            drop(probe);
            while received.load(Ordering::Relaxed) < first_len
                || !std::fs::metadata(&path).is_ok_and(|meta| meta.len() == first_len as u64)
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
            assert_eq!(std::fs::metadata(&path).unwrap().len(), first_len as u64);
            mode.set_limits(Default::default());

            // Server stops supporting ranges after the first piece. The previous bytes
            // must be discarded, even when the replacement representation is different.
            let mut rejected = false;
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                let mut ranged = false;
                let mut has_request = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.is_empty() {
                        break;
                    }
                    has_request = true;
                    ranged |= line.to_lowercase().starts_with("range:");
                }
                if !has_request {
                    continue;
                }
                let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n");
                if ranged {
                    rejected = true;
                    let _ = socket.write_all(header.as_bytes()).await;
                    continue;
                }
                assert!(rejected);
                socket.write_all(header.as_bytes()).await.unwrap();
                socket.write_all(&payload).await.unwrap();
                break;
            }
        };
        let request = stage_content(&client, &url, options, &mode, path.clone());
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(request, server) })
            .await
            .unwrap();
        let (staged, hash) = result.unwrap();
        assert_eq!(hash, <[u8; 20]>::from(Sha1::digest(&payload)));
        assert_eq!(std::fs::read(&path).unwrap(), payload);
        assert_eq!(received.load(Ordering::Relaxed), total);
        drop(staged);
        std::fs::remove_dir(root).unwrap();
    }

    #[tokio::test]
    async fn parallel_range_downloads_assemble_in_order_and_retry_transient_chunks() {
        use std::sync::atomic::AtomicUsize;

        let payload: Vec<u8> = (0..(3 * 1024 * 1024u32)).map(|i| (i.wrapping_mul(31) >> 8) as u8).collect();
        let range_requests = Arc::new(AtomicUsize::new(0));
        let transient_injected = Arc::new(AtomicUsize::new(0));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let data = Arc::new(payload.clone());
        let rr = Arc::clone(&range_requests);
        let ti = Arc::clone(&transient_injected);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let data = Arc::clone(&data);
                let rr = Arc::clone(&rr);
                let ti = Arc::clone(&ti);
                std::thread::spawn(move || {
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut range = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) <= 2 {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("range")
                        {
                            range = Some(v.trim().to_owned());
                        }
                    }
                    if let Some(r) = range
                        && let Some(spec) = r.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        let count = rr.fetch_add(1, Ordering::SeqCst);
                        // Inject one transient 503 on a non-zero chunk to verify chunk-level retry.
                        if count == 2 && ti.fetch_add(1, Ordering::SeqCst) == 0 {
                            let head =
                                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(head.as_bytes());
                            return;
                        }
                        let slice = &data[start..=end.min(data.len() - 1)];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            end.min(data.len() - 1),
                            data.len(),
                            slice.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(slice);
                    } else {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&data);
                    }
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let gameplay = crate::gameplay::Gameplay::default();
        let reported = Arc::new(AtomicUsize::new(0));
        let reported_cb = Arc::clone(&reported);
        let progress = move |n: usize| {
            reported_cb.fetch_add(n, Ordering::Relaxed);
        };
        let bytes = download_bytes(
            &client,
            &format!("http://{addr}/large.jar"),
            DownloadOptions {
                expected_size: Some(payload.len() as u64),
                on_progress: Some(&progress),
                ..DownloadOptions::default()
            },
            &gameplay,
        )
        .await
        .unwrap();
        assert_eq!(bytes.as_ref(), payload.as_slice());
        assert_eq!(reported.load(Ordering::Relaxed), payload.len());
        assert!(range_requests.load(Ordering::SeqCst) >= 4);
        assert_eq!(transient_injected.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn parallel_range_falls_back_cleanly_on_200_ok_without_extra_request() {
        use std::sync::atomic::AtomicUsize;

        let payload = vec![0x5Au8; 2 * 1024 * 1024 + 123];
        let request_count = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let data = Arc::new(payload.clone());
        let rc = Arc::clone(&request_count);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let data = Arc::clone(&data);
                let rc = Arc::clone(&rc);
                std::thread::spawn(move || {
                    rc.fetch_add(1, Ordering::SeqCst);
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line);
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) <= 2 {
                            break;
                        }
                    }
                    let head =
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len());
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&data);
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let gameplay = crate::gameplay::Gameplay::default();
        let bytes = download_bytes(
            &client,
            &format!("http://{addr}/no-range.jar"),
            DownloadOptions {
                expected_size: Some(payload.len() as u64),
                ..DownloadOptions::default()
            },
            &gameplay,
        )
        .await
        .unwrap();
        assert_eq!(bytes.as_ref(), payload.as_slice());
        assert_eq!(
            request_count.load(Ordering::SeqCst),
            1,
            "200 OK fallback should not issue a second request"
        );
    }

    #[cfg(unix)]
    #[test]
    fn prune_rejects_a_link_anywhere_in_the_cache_path() {
        let dir = temp_dir("prune-link");
        let outside = dir.join("other");
        std::fs::create_dir_all(outside.join("jars")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("aurora")).unwrap();
        let jar = outside.join("jars").join(format!("{}.jar", "aa".repeat(32)));
        std::fs::write(&jar, b"outside cache").unwrap();
        let report = JarCache::new(dir.join("aurora").join("jars")).prune(&HashSet::new(), 0, Duration::ZERO);
        assert_eq!(report, PruneReport::default());
        assert!(jar.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
