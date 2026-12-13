//! Artwork for content that carries none of its own, such as shader packs, which ship no icon. Each file is looked
//! up on Modrinth by its SHA-1, and the project's icon is downloaded, normalised like a bundled icon and cached under
//! `contentmeta/artwork/<sha1>.png`. A file Modrinth does not know gets a `<sha1>.none` marker, so it is asked about
//! again only after a week. The icon is only ever shown; nothing is installed or run from it.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use bridge::instance::{ContentFolder, InstanceID};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rustc_hash::FxHashSet;
use schema::modrinth::{ModrinthProjectsRequest, ModrinthVersionsFromHashesRequest};

use crate::{
    BackendState,
    metadata::items::{ModrinthProjectsMetadataItem, ModrinthVersionsFromHashesMetadataItem},
};

/// How long a "not on Modrinth" answer is trusted.
const MISSING_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The largest icon downloaded.
const MAX_ICON_BYTES: usize = 4 * 1024 * 1024;
/// Hashes asked about in one request.
const BATCH: usize = 100;

/// Hashes being looked up right now, so overlapping folder loads never ask twice.
static IN_FLIGHT: Lazy<Mutex<FxHashSet<[u8; 20]>>> = Lazy::new(Default::default);

/// The cached icon for `hash`, if one was found earlier.
pub fn cached(artwork_dir: &Path, hash: &[u8; 20]) -> Option<Vec<u8>> {
    std::fs::read(artwork_dir.join(format!("{}.png", hex::encode(hash)))).ok()
}

fn missing_marker(artwork_dir: &Path, hash: &[u8; 20]) -> PathBuf {
    artwork_dir.join(format!("{}.none", hex::encode(hash)))
}

/// Whether `hash` needs asking about: no icon cached and no recent "not on Modrinth" answer.
fn needs_lookup(artwork_dir: &Path, hash: &[u8; 20]) -> bool {
    if artwork_dir.join(format!("{}.png", hex::encode(hash))).is_file() {
        return false;
    }
    let recent = std::fs::metadata(missing_marker(artwork_dir, hash))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age < MISSING_FOR);
    !recent
}

/// During play keep one pending lookup per folder, without retaining old summaries or
/// touching the disk. Only the most recently published list is relevant when play ends.
pub async fn fill(backend: Arc<BackendState>, id: InstanceID, folder: ContentFolder) {
    backend.gameplay.wait_for_background().await;
    let candidates = {
        let mut state = backend.instance_state.write();
        let Some(instance) = state.instances.get_mut(id) else {
            return;
        };
        instance.content_state[folder].take_artwork_candidates()
    };
    if candidates.is_empty() {
        return;
    }
    let artwork_dir = backend.directories.content_meta_dir.join("artwork");
    let dir = artwork_dir.clone();
    let Ok(wanted) = backend.gameplay.run_file_work(move |_| {
        // Never hold the shared in-flight lock across filesystem calls.
        let mut wanted: Vec<_> = candidates.into_iter().filter(|hash| needs_lookup(&dir, hash)).collect();
        {
            let mut in_flight = IN_FLIGHT.lock();
            wanted.retain(|hash| in_flight.insert(*hash));
        }
        scopeguard::guard(wanted, |hashes| {
            let mut in_flight = IN_FLIGHT.lock();
            for hash in hashes {
                in_flight.remove(&hash);
            }
        })
    }).await else {
        return;
    };
    if wanted.is_empty() {
        return;
    }

    let mut saved = FxHashSet::default();
    for batch in wanted.chunks(BATCH) {
        backend.gameplay.wait_for_background().await;
        match lookup(&backend, &artwork_dir, batch).await {
            Ok(found) => saved.extend(found),
            Err(error) => log::debug!("Unable to look up content artwork on Modrinth: {error}"),
        }
    }
    if !saved.is_empty() {
        for hash in &saved {
            backend.mod_metadata_manager.forget(hash);
        }
        if let Some(instance) = backend.instance_state.write().instances.get_mut(id) {
            let changes = instance.content_state[folder].artwork_changes(&saved);
            instance.mark_content_dirty(&backend, folder, changes, true);
        }
    }
}

/// Returns only hashes whose icons were successfully written.
async fn lookup(backend: &Arc<BackendState>, artwork_dir: &Path, hashes: &[[u8; 20]]) -> Result<Vec<[u8; 20]>, String> {
    let request = ModrinthVersionsFromHashesRequest {
        hashes: hashes.iter().map(|hash| Arc::from(hex::encode(hash))).collect(),
        algorithm: "sha1".into(),
    };
    let versions = backend
        .meta
        .fetch(ModrinthVersionsFromHashesMetadataItem(&request))
        .await
        .map_err(|error| error.to_string())?;

    let project_ids: Vec<Arc<str>> = {
        let mut ids: Vec<Arc<str>> = versions.0.values().flatten().map(|version| version.project_id.clone()).collect();
        ids.sort();
        ids.dedup();
        ids
    };
    let icons: std::collections::HashMap<Arc<str>, Arc<str>> = if project_ids.is_empty() {
        Default::default()
    } else {
        let request = ModrinthProjectsRequest {
            ids: project_ids.into(),
        };
        backend.gameplay.wait_for_background().await;
        let projects = backend
            .meta
            .fetch(ModrinthProjectsMetadataItem(&request))
            .await
            .map_err(|error| error.to_string())?;
        projects
            .0
            .iter()
            .filter_map(|project| Some((project.id.clone(), project.icon_url.clone()?)))
            .collect()
    };

    let artwork_dir_owned = artwork_dir.to_path_buf();
    backend
        .gameplay
        .run_file_work(move |_| std::fs::create_dir_all(&artwork_dir_owned))
        .await
        .map_err(|err| err.to_string())?
        .map_err(|error| error.to_string())?;

    let client = backend.http_client_provider.redirecting();

    // Group hashes by unique HTTPS icon URL so duplicate icons are downloaded & normalized once.
    let mut url_to_hashes: rustc_hash::FxHashMap<Arc<str>, Vec<[u8; 20]>> = Default::default();
    let mut missing_hashes: Vec<[u8; 20]> = Vec::new();
    for &hash in hashes {
        let hex = hex::encode(hash);
        let icon_url = versions
            .0
            .get(hex.as_str())
            .and_then(Option::as_ref)
            .and_then(|version| icons.get(&version.project_id));
        match icon_url {
            Some(url) if url.starts_with("https://") => {
                url_to_hashes.entry(url.clone()).or_default().push(hash);
            },
            _ => missing_hashes.push(hash),
        }
    }

    use futures::StreamExt;
    let artwork_dir_arc: Arc<Path> = Arc::from(artwork_dir);
    let results: Vec<Vec<[u8; 20]>> = futures::stream::iter(url_to_hashes.into_iter())
        .map(|(url, group_hashes)| {
            let client = client.clone();
            let artwork_dir = Arc::clone(&artwork_dir_arc);
            async move {
                let bytes = download_icon(&backend.gameplay, &client, &url).await;
                backend.gameplay.run_file_work(move |_| {
                    let icon = bytes.as_deref().and_then(crate::mod_metadata::load_icon_bytes);
                    let mut group_found = Vec::new();
                    match icon {
                        Some(icon) => {
                            for hash in group_hashes {
                                let hex = hex::encode(hash);
                                if crate::fs::write_atomic(&artwork_dir.join(format!("{hex}.png")), &icon).is_ok() {
                                    _ = std::fs::remove_file(missing_marker(&artwork_dir, &hash));
                                    group_found.push(hash);
                                }
                            }
                        },
                        None => {
                            for hash in group_hashes {
                                _ = crate::fs::write_atomic(&missing_marker(&artwork_dir, &hash), b"");
                            }
                        },
                    }
                    group_found
                })
                .await
                .unwrap_or_default()
            }
        })
        .buffer_unordered(if backend.gameplay.quiet() { 1 } else { 12 })
        .collect()
        .await;

    if !missing_hashes.is_empty() {
        let artwork_dir = Arc::clone(&artwork_dir_arc);
        let _ = backend.gameplay.run_file_work(move |_| {
            for hash in missing_hashes {
                _ = crate::fs::write_atomic(&missing_marker(&artwork_dir, &hash), b"");
            }
        })
        .await;
    }

    Ok(results.into_iter().flatten().collect())
}

/// A pause discards a partial icon. It must never create a week-long missing-icon marker.
async fn download_icon(gameplay: &aurora::gameplay::Gameplay, client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    loop {
        gameplay.wait_for_background().await;
        let request = async {
            let response = client.get(url).send().await.ok()?.error_for_status().ok()?;
            read_icon(response, MAX_ICON_BYTES).await
        };
        if let Some(result) = gameplay.until_network_paused(request).await {
            return result;
        }
    }
}

/// Stop reading as soon as an icon exceeds the limit, even without a Content-Length header.
async fn read_icon(mut response: reqwest::Response, limit: usize) -> Option<Vec<u8>> {
    if response.content_length().is_some_and(|length| length > limit as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > limit - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn paused_icon_drops_the_partial_response_then_retries_after_play() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/icon", listener.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let gameplay = aurora::gameplay::Gameplay::default();
        let server = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 512];
            assert!(stream.read(&mut buffer).await.unwrap() > 0);
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabc").await.unwrap();
            gameplay.set_limits(aurora::gameplay::Limits {
                defer_network: true,
                ..Default::default()
            });
            // A client dropping an unread response can send either FIN or RST.
            assert!(!matches!(stream.read(&mut buffer).await, Ok(n) if n > 0));
            assert!(tokio::time::timeout(Duration::from_millis(50), listener.accept()).await.is_err());
            gameplay.set_limits(Default::default());
            let (mut retry, _) = listener.accept().await.unwrap();
            assert!(retry.read(&mut buffer).await.unwrap() > 0);
            retry.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n123456").await.unwrap();
        };
        let ((), icon) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, download_icon(&gameplay, &client, &url))
        })
        .await
        .unwrap();
        assert_eq!(icon.unwrap(), b"123456");
    }

    #[tokio::test]
    async fn oversized_chunked_icon_stops_before_the_next_chunk() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/icon", listener.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let server = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 512];
            assert!(stream.read(&mut buffer).await.unwrap() > 0);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n1234\r\n2\r\n56\r\n")
                .await
                .unwrap();
            // Never send the terminating chunk. The reader has enough information to stop.
            std::future::pending::<()>().await;
        };
        let download = async { read_icon(client.get(url).send().await.unwrap(), 5).await };
        tokio::select! {
            _ = server => unreachable!(),
            result = download => assert_eq!(result, None),
            _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("still reading an oversized icon"),
        }
    }
}
