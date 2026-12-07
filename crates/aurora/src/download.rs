//! Downloads release JARs into a cache addressed only by their verified SHA-256.
//!
//! A cached file is trusted only after its bytes are hashed again, and a damaged one is replaced only by a complete
//! verified download. Remote names never choose local paths.

use std::{
    collections::HashSet,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::{Error, github::ReleaseAsset, invalid};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedJar {
    pub path: PathBuf,
    pub sha256: [u8; 32],
    /// The SHA-1 of the same verified bytes, which Pandora's content library uses as its key.
    pub sha1: [u8; 20],
    pub size: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub removed_files: usize,
    pub freed_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct JarCache {
    dir: PathBuf,
}

impl JarCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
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
            if !meta.file_type().is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
            let len = meta.len();

            if name.starts_with('.') && name.ends_with(".part") {
                if age >= stale_part_age && std::fs::remove_file(&path).is_ok() {
                    report.removed_files += 1;
                    report.freed_bytes += len;
                }
                continue;
            }

            let Some(hex_digest) = name.strip_suffix(".jar") else {
                continue;
            };
            if hex_digest.len() != 64 {
                continue;
            }
            let mut digest = [0u8; 32];
            if hex::decode_to_slice(hex_digest, &mut digest).is_err() {
                continue;
            }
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
                if std::fs::remove_file(&path).is_ok() {
                    report.removed_files += 1;
                    report.freed_bytes += len;
                }
            }
        }

        report
    }

    /// Returns the verified JAR for `asset`, downloading it when the cache has no intact copy.
    pub async fn acquire(&self, client: &reqwest::Client, asset: &ReleaseAsset) -> Result<VerifiedJar, Error> {
        std::fs::create_dir_all(&self.dir)?;
        let target = self.dir.join(format!("{}.jar", hex::encode(asset.sha256)));

        if let Some(verified) = verify_file(&target, asset).await? {
            return Ok(verified);
        }

        let partial = self.dir.join(format!(".{}-{}.part", hex::encode(asset.sha256), next_download_id()));
        let result = download(client, asset, &partial).await;
        let verified = match result {
            Ok(verified) => verified,
            Err(error) => {
                _ = std::fs::remove_file(&partial);
                return Err(error);
            },
        };
        if let Err(error) = replace_file(&partial, &target) {
            _ = std::fs::remove_file(&partial);
            // Another acquisition may have completed the same object first.
            if let Some(verified) = verify_file(&target, asset).await? {
                return Ok(verified);
            }
            return Err(error.into());
        }
        Ok(VerifiedJar {
            path: target,
            ..verified
        })
    }
}

fn next_download_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        std::fs::remove_file(to)?;
    }
    std::fs::rename(from, to)
}

/// Hashes an existing cache object. A missing object is `None`; a damaged one is removed and reported as `None`.
async fn verify_file(path: &Path, asset: &ReleaseAsset) -> Result<Option<VerifiedJar>, Error> {
    let path = path.to_owned();
    let expected = asset.clone();
    tokio::task::spawn_blocking(move || -> Result<Option<VerifiedJar>, Error> {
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
            Ok((sha256, sha1)) => Ok(Some(VerifiedJar {
                path,
                sha256,
                sha1,
                size: expected.size,
            })),
            Err(_) => {
                log::warn!("Discarding a damaged cached {}", expected.file_name);
                std::fs::remove_file(&path)?;
                Ok(None)
            },
        }
    })
    .await
    .map_err(|_| invalid("Verifying a cached JAR failed"))?
}

async fn download(client: &reqwest::Client, asset: &ReleaseAsset, partial: &Path) -> Result<VerifiedJar, Error> {
    check_url(&asset.url)?;
    let mut response = client
        .get(&asset.url)
        .timeout(std::time::Duration::from_secs(300))
        .send()
        .await
        .map_err(|_| Error::Unavailable(format!("Could not download {}", asset.file_name)))?;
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

    let mut file = std::fs::File::create(partial)?;
    let mut hashes = Hashes::default();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Error::Unavailable(format!("Could not download {}", asset.file_name)))?
    {
        hashes.update(&chunk);
        if hashes.size > asset.size {
            return Err(invalid(format!("{} is larger than its published size", asset.file_name)));
        }
        file.write_all(&chunk)?;
    }
    file.sync_all()?;
    drop(file);

    let (sha256, sha1) = hashes.finish(asset)?;
    Ok(VerifiedJar {
        path: partial.to_owned(),
        sha256,
        sha1,
        size: asset.size,
    })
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

    fn finish(self, expected: &ReleaseAsset) -> Result<([u8; 32], [u8; 20]), Error> {
        let sha256: [u8; 32] = self.sha256.finalize().into();
        if self.size != expected.size || sha256 != expected.sha256 {
            return Err(invalid(format!("{} does not match GitHub's published SHA-256", expected.file_name)));
        }
        Ok((sha256, self.sha1.finalize().into()))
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
        let dir = std::env::temp_dir().join(format!("aurora-crate-test-{}-{name}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn downloads_verifies_and_reuses_intact_objects() {
        let bytes = b"verified jar bytes".to_vec();
        let base = serve(vec![("/a.jar".into(), bytes.clone())]);
        let dir = temp_dir("download");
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
        std::fs::remove_dir_all(&dir).unwrap();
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

    #[test]
    fn only_https_or_loopback_http() {
        assert!(check_url("https://github.com/a.jar").is_ok());
        assert!(check_url("http://127.0.0.1:8080/a.jar").is_ok());
        assert!(check_url("http://github.com/a.jar").is_err());
        assert!(check_url("file:///C:/a.jar").is_err());
    }

    #[test]
    fn prunes_excess_unreferenced_jars_while_keeping_referenced_and_foreign_files() {
        let dir = temp_dir("prune");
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
        let active_part = dir.join(format!(".{}-1-0.part", hex::encode(extra1)));

        std::fs::write(&keep_path, b"keep-me").unwrap();
        std::fs::write(&extra1_path, b"extra-1").unwrap();
        std::fs::write(&extra2_path, b"extra-2").unwrap();
        std::fs::write(&extra3_path, b"extra-3").unwrap();
        std::fs::write(&foreign, b"do not touch").unwrap();
        std::fs::write(&active_part, b"in-flight").unwrap();

        let mut keep = HashSet::new();
        keep.insert(keep_hash);

        let report = cache.prune(&keep, 1, Duration::from_secs(3600));
        assert_eq!(report.removed_files, 2);
        assert_eq!(report.freed_bytes, 14);
        assert!(keep_path.exists());
        assert!(foreign.exists());
        assert!(active_part.exists());

        let remaining_extras = [&extra1_path, &extra2_path, &extra3_path].into_iter().filter(|p| p.exists()).count();
        assert_eq!(remaining_extras, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
