//! Artwork for content that carries none of its own, such as shader packs, which ship no icon. Each file is looked
//! up on Modrinth by its SHA-1, and the project's icon is downloaded, normalised like a bundled icon and cached under
//! `contentmeta/artwork/<sha1>.png`. A file Modrinth does not know gets a `<sha1>.none` marker, so it is asked about
//! again only after a week. The icon is only ever shown; nothing is installed or run from it.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use bridge::instance::{ContentFolder, InstanceContentSummary, InstanceID};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rustc_hash::FxHashSet;
use schema::modrinth::{ModrinthProjectsRequest, ModrinthVersionsFromHashesRequest};

use crate::{
    BackendState,
    fs::FolderChanges,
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

/// Finds artwork for content in `summaries` that has none, then reloads the folder when any arrived. Runs in the
/// background after a content folder loads; failures only mean no artwork.
pub async fn fill(
    backend: Arc<BackendState>,
    id: InstanceID,
    folder: ContentFolder,
    summaries: Arc<[InstanceContentSummary]>,
) {
    let artwork_dir = backend.directories.content_meta_dir.join("artwork");
    let wanted: Vec<[u8; 20]> = {
        let mut in_flight = IN_FLIGHT.lock();
        let mut wanted = Vec::new();
        for summary in summaries.iter().filter(|summary| summary.content_summary.png_icon.is_none()) {
            let hash = summary.content_summary.hash;
            if hash != [0; 20] && !in_flight.contains(&hash) && needs_lookup(&artwork_dir, &hash) {
                in_flight.insert(hash);
                wanted.push(hash);
            }
        }
        wanted
    };
    if wanted.is_empty() {
        return;
    }

    let mut found_any = false;
    for batch in wanted.chunks(BATCH) {
        match lookup(&backend, &artwork_dir, batch).await {
            Ok(found) => found_any |= found,
            Err(error) => log::debug!("Unable to look up content artwork on Modrinth: {error}"),
        }
    }
    {
        let mut in_flight = IN_FLIGHT.lock();
        for hash in &wanted {
            in_flight.remove(hash);
        }
    }

    if found_any {
        for hash in &wanted {
            backend.mod_metadata_manager.forget(hash);
        }
        if let Some(instance) = backend.instance_state.write().instances.get_mut(id) {
            instance.mark_content_dirty(&backend, folder, FolderChanges::all_dirty(), true);
        }
    }
}

/// Looks up one batch of hashes and caches what it finds. Returns whether any icon was saved.
async fn lookup(backend: &Arc<BackendState>, artwork_dir: &Path, hashes: &[[u8; 20]]) -> Result<bool, String> {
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

    std::fs::create_dir_all(artwork_dir).map_err(|error| error.to_string())?;
    let client = backend.http_client_provider.redirecting();
    let mut found = false;
    for hash in hashes {
        let hex = hex::encode(hash);
        let icon_url = versions
            .0
            .get(hex.as_str())
            .and_then(Option::as_ref)
            .and_then(|version| icons.get(&version.project_id));
        let icon = match icon_url {
            Some(url) if url.starts_with("https://") => download_icon(&client, url).await,
            _ => None,
        };
        match icon {
            Some(icon) => {
                if crate::fs::write_safe(&artwork_dir.join(format!("{hex}.png")), &icon).is_ok() {
                    _ = std::fs::remove_file(missing_marker(artwork_dir, hash));
                    found = true;
                }
            },
            None => {
                _ = crate::fs::write_safe(&missing_marker(artwork_dir, hash), b"");
            },
        }
    }
    Ok(found)
}

/// Downloads an icon and normalises it to the 64×64 PNG bundled icons use. Anything that is not a decodable image
/// within `MAX_ICON_BYTES` is ignored.
async fn download_icon(client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let response = client.get(url).send().await.ok()?.error_for_status().ok()?;
    if response.content_length().is_some_and(|length| length as usize > MAX_ICON_BYTES) {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    if bytes.len() > MAX_ICON_BYTES {
        return None;
    }
    crate::mod_metadata::load_icon_bytes(&bytes).map(|icon| icon.to_vec())
}
