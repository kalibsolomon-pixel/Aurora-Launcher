//! Downloads release JARs into a cache addressed only by their verified SHA-256.
//!
//! A cached file is trusted only after its bytes are hashed again, and a damaged one is replaced only by a complete
//! verified download. Remote names never choose local paths.

use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::{Duration, SystemTime},
};

use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::{
    Error, checked_directory, checked_metadata, github::ReleaseAsset, invalid, is_link, mutation_id,
    request_failure_cause,
};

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
        let mut buffer = vec![0u8; 64 * 1024];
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
    check_url(&asset.url)?;
    let (transfer, client) = gameplay.begin_request(clients).await;
    // Keep a five-minute network budget independent of time spent yielding to a game.
    // The effective share can change mid-file as other transfers start or stop.
    let mut deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    let timed_out = || Error::Unavailable(format!("Downloading {} timed out", asset.file_name));
    let mut response = tokio::time::timeout_at(deadline, client.get(&asset.url).send())
        .await
        .map_err(|_| timed_out())?
        .map_err(|error| download_error(asset, &error))?;
    check_url(response.url().as_str())?;
    if !response.status().is_success() {
        return Err(Error::Unavailable(format!(
            "Downloading {} failed with HTTP {}",
            asset.file_name,
            response.status().as_u16()
        )));
    }
    if response.content_length().is_some_and(|length| length != asset.size) {
        return Err(invalid(format!("{} does not have its published size", asset.file_name)));
    }

    let partial_owned = partial.to_path_buf();
    let asset_owned = asset.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(16);

    let writer_task = tokio::task::spawn_blocking(move || -> Result<_, Error> {
        let (staged, file) = StagedDownload::create(partial_owned)?;
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
        let mut hashes = Hashes::default();
        while let Some(chunk) = rx.blocking_recv() {
            hashes.update(&chunk);
            if hashes.size > asset_owned.size {
                return Err(invalid(format!("{} is larger than its published size", asset_owned.file_name)));
            }
            writer.write_all(&chunk)?;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        Ok((staged, hashes.finish(&asset_owned)?))
    });

    let mut download_err: Option<Error> = None;
    loop {
        match tokio::time::timeout_at(deadline, response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let start = tokio::time::Instant::now();
                gameplay.pace(chunk.len()).await;
                deadline += start.elapsed();
                if tx.send(chunk).await.is_err() {
                    break;
                }
            },
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                download_err = Some(download_error(asset, &error));
                break;
            },
            Err(_) => {
                download_err = Some(timed_out());
                break;
            },
        }
    }
    drop(tx);
    drop(transfer);

    match download_err {
        Some(err) => {
            let _ = writer_task.await;
            Err(err)
        },
        None => writer_task.await.map_err(|_| invalid("Writing downloaded JAR failed"))?,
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
    use std::{io::BufRead, net::TcpListener, sync::Arc};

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
