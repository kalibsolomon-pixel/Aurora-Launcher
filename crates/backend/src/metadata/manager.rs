use std::{
    collections::{HashMap, VecDeque}, fmt::Display, path::Path, sync::Arc, time::{Duration, Instant}
};

use bridge::notify_signal::{KeepAliveNotifySignal, KeepAliveNotifySignalHandle};
use parking_lot::Mutex;
use reqwest::StatusCode;
use rustc_hash::FxHashMap;
use schema::{
    assets_index::AssetsIndex,
    curseforge::{
        CurseforgeChangelogRequest, CurseforgeChangelogResult, CurseforgeFingerprintRequest, CurseforgeFingerprintResponse, CurseforgeGetFilesRequest, CurseforgeGetModFilesRequest, CurseforgeGetModFilesResult, CurseforgeProject, CurseforgeSearchRequest, CurseforgeSearchResult
    },
    fabric_launch::FabricLaunch, fabric_loader_manifest::FabricLoaderManifest,
    forge::{ForgeMavenManifest, NeoforgeMavenManifest}, java_runtime_component::JavaRuntimeComponentManifest,
    java_runtimes::JavaRuntimes,
    modrinth::{
        ModrinthChangelogRequest, ModrinthChangelogResult, ModrinthProjectRequest,
        ModrinthProjectResult, ModrinthProjectVersion, ModrinthProjectVersionsRequest,
        ModrinthProjectVersionsResult, ModrinthProjectsRequest, ModrinthProjectsResponse,
        ModrinthSearchRequest, ModrinthSearchResult, ModrinthVersionFileUpdateResult,
        ModrinthVersionsFromHashesRequest, ModrinthVersionsFromHashesResponse
    },
    version::MinecraftVersion, version_manifest::MinecraftVersionManifest
};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use tokio::{sync::Semaphore, task::JoinHandle};
use ustr::Ustr;

use crate::{HttpClientProvider, metadata::items::{MetadataItem, ModrinthV3VersionUpdateMetadataItem, ModrinthVersionUpdateMetadataItem}};

pub struct MetaState<T> {
    keep_alive: Option<KeepAliveNotifySignalHandle>,
    load_state: MetaLoadState<T>,
    failure_count: usize,
}

impl <T> Default for MetaState<T> {
    fn default() -> Self {
        Self {
            keep_alive: None,
            load_state: MetaLoadState::Unloaded,
            failure_count: 0
        }
    }
}

impl <T> Drop for MetaState<T> {
    fn drop(&mut self) {
        match &self.load_state {
            MetaLoadState::Pending(handle) => handle.abort(),
            _ => {}
        }
    }
}

impl <T> MetaState<T> {
    pub fn should_reload(&self, force: bool) -> bool {
        match self.load_state {
            MetaLoadState::Unloaded => true,
            MetaLoadState::Pending(_) => false,
            MetaLoadState::PendingOther(_) => false,
            MetaLoadState::Loaded(_) | MetaLoadState::Error(_) => {
                force || self.keep_alive.as_ref().map(|h| !h.is_alive()).unwrap_or(false)
            },
        }
    }
}

pub type MetaStateWrapper<T> = Arc<Mutex<MetaState<T>>>;

#[derive(Default)]
pub struct MetadataManagerStates {
    pub(super) minecraft_version_manifest: MetaStateWrapper<MinecraftVersionManifest>,
    pub(super) mojang_java_runtimes: MetaStateWrapper<JavaRuntimes>,
    pub(super) fabric_loader_manifest: MetaStateWrapper<FabricLoaderManifest>,
    pub(super) neoforge_installer_maven_manifest: MetaStateWrapper<NeoforgeMavenManifest>,
    pub(super) forge_installer_maven_manifest: MetaStateWrapper<ForgeMavenManifest>,
    pub(super) fabric_launch: HashMap<(Ustr, Ustr), MetaStateWrapper<FabricLaunch>>,
    pub(super) version_info: HashMap<Ustr, MetaStateWrapper<MinecraftVersion>>,
    pub(super) assets_index: HashMap<Ustr, MetaStateWrapper<AssetsIndex>>,
    pub(super) java_runtime_manifests: HashMap<Ustr, MetaStateWrapper<JavaRuntimeComponentManifest>>,
    pub(super) modrinth_search: HashMap<ModrinthSearchRequest, MetaStateWrapper<ModrinthSearchResult>>,
    pub(super) modrinth_project_versions: HashMap<ModrinthProjectVersionsRequest, MetaStateWrapper<ModrinthProjectVersionsResult>>,
    pub(super) modrinth_project: HashMap<ModrinthProjectRequest, MetaStateWrapper<ModrinthProjectResult>>,
    pub(super) modrinth_projects: HashMap<ModrinthProjectsRequest, MetaStateWrapper<ModrinthProjectsResponse>>,
    pub(super) modrinth_versions: HashMap<Arc<str>, MetaStateWrapper<ModrinthProjectVersion>>,
    pub(super) modrinth_changelogs: HashMap<ModrinthChangelogRequest, MetaStateWrapper<ModrinthChangelogResult>>,
    pub(super) modrinth_version_v2_updates: HashMap<ModrinthVersionUpdateMetadataItem, MetaStateWrapper<ModrinthVersionFileUpdateResult>>,
    pub(super) modrinth_version_v3_updates: HashMap<ModrinthV3VersionUpdateMetadataItem, MetaStateWrapper<ModrinthVersionFileUpdateResult>>,
    pub(super) modrinth_versions_from_hashes: HashMap<ModrinthVersionsFromHashesRequest, MetaStateWrapper<ModrinthVersionsFromHashesResponse>>,
    pub(super) curseforge_search: HashMap<CurseforgeSearchRequest, MetaStateWrapper<CurseforgeSearchResult>>,
    pub(super) curseforge_get_mod_files: HashMap<CurseforgeGetModFilesRequest, MetaStateWrapper<CurseforgeGetModFilesResult>>,
    pub(super) curseforge_get_files: HashMap<CurseforgeGetFilesRequest, MetaStateWrapper<CurseforgeGetModFilesResult>>,
    pub(super) curseforge_changelogs: HashMap<CurseforgeChangelogRequest, MetaStateWrapper<CurseforgeChangelogResult>>,
    pub(super) curseforge_fingerprints: HashMap<CurseforgeFingerprintRequest, MetaStateWrapper<CurseforgeFingerprintResponse>>,
    pub(super) curseforge_projects: HashMap<u32, MetaStateWrapper<CurseforgeProject>>,
}

#[derive(Clone, Copy, enum_map::Enum)]
enum ExpirationDuration {
    Success,
    RetryError1,
    RetryError2,
    RetryError3,
    RetryError4,
}

impl ExpirationDuration {
    pub fn duration(self) -> Duration {
        match self {
            ExpirationDuration::Success => Duration::from_secs(5 * 60),
            ExpirationDuration::RetryError1 => Duration::from_secs(1),
            ExpirationDuration::RetryError2 => Duration::from_secs(3),
            ExpirationDuration::RetryError3 => Duration::from_secs(9),
            ExpirationDuration::RetryError4 => Duration::from_secs(27),
        }
    }
}

pub struct MetadataManager {
    states: Mutex<MetadataManagerStates>,

    pub(super) metadata_cache: Arc<Path>,
    pub(super) version_manifest_cache: Arc<Path>,
    pub(super) mojang_java_runtimes_cache: Arc<Path>,
    pub(super) fabric_loader_manifest_cache: Arc<Path>,
    pub(super) neoforge_installer_maven_cache: Arc<Path>,
    pub(super) forge_installer_maven_cache: Arc<Path>,

    expiring: enum_map::EnumMap<ExpirationDuration, Mutex<VecDeque<(Instant, KeepAliveNotifySignal)>>>,
    per_host_semaphore: Mutex<FxHashMap<String, Arc<Semaphore>>>,

    http_client: HttpClientProvider,
}

#[derive(thiserror::Error, Clone, Debug)]
pub enum MetaLoadError {
    InvalidHash,
    Reqwest(Arc<reqwest::Error>),
    TokioJoin(Arc<tokio::task::JoinError>),
    // Parsing
    SerdeJson(Arc<serde_json::Error>),
    SerdeXml(Arc<serde_xml_rs::Error>),
    // External
    Error(Arc<str>),
    ErrorWithDescription(Arc<str>, Arc<str>),
    NonOK(u16),
}

impl MetaLoadError {
    pub fn should_retry_error(&self) -> bool {
        match self {
            MetaLoadError::Reqwest(_) => true,
            MetaLoadError::NonOK(n) => *n >= 500 && *n <= 599, // retry on server errors
            _ => false,
        }
    }
}

impl Display for MetaLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidHash => {
                f.write_str("Data did not match expected hash")
            },
            Self::Reqwest(error) => {
                if let Some(url) = error.url() {
                    if error.is_connect() {
                        return f.write_fmt(format_args!("Unable to connect to {}", url));
                    } else if error.is_timeout() {
                        return f.write_fmt(format_args!("Connection to {} timed out", url));
                    } else if error.is_decode() {
                        return f.write_fmt(format_args!("Unable to decode response from {}", url));
                    } else if error.is_builder() {
                        return f.write_fmt(format_args!("Unexpected error while constructing request to {}", url));
                    }
                } else if error.is_connect() {
                    return f.write_str("Unable to connect");
                } else if error.is_timeout() {
                    return f.write_str("Connection timed out");
                } else if error.is_decode() {
                    return f.write_str("Unable to decode response");
                } else if error.is_builder() {
                    return f.write_str("Unexpected error while constructing request");
                }

                f.debug_tuple("Reqwest").field(error).finish()
            },
            Self::SerdeJson(_) => {
                f.write_str("Json data was missing or malformed")
            }
            Self::SerdeXml(_) => {
                f.write_str("XML data was missing or malformed")
            }
            Self::Error(error) => {
                f.write_fmt(format_args!("{}", *error))
            }
            Self::ErrorWithDescription(error, description) => {
                f.write_fmt(format_args!("{}\nDescription: {}", *error, *description))
            }
            Self::NonOK(status_code) => {
                f.write_fmt(format_args!("Non-OK response: {}", *status_code))
            }
            Self::TokioJoin(error) => f.debug_tuple("TokioJoin").field(error).finish(),
        }
    }
}

impl From<reqwest::Error> for MetaLoadError {
    fn from(error: reqwest::Error) -> Self {
        Self::Reqwest(Arc::new(error))
    }
}

impl From<serde_json::Error> for MetaLoadError {
    fn from(error: serde_json::Error) -> Self {
        Self::SerdeJson(Arc::new(error))
    }
}

impl From<serde_xml_rs::Error> for MetaLoadError {
    fn from(error: serde_xml_rs::Error) -> Self {
        Self::SerdeXml(Arc::new(error))
    }
}

impl From<tokio::task::JoinError> for MetaLoadError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::TokioJoin(Arc::new(error))
    }
}

#[derive(Default)]
pub enum MetaLoadState<T> {
    #[default]
    Unloaded,
    Pending(JoinHandle<Result<Arc<T>, MetaLoadError>>),
    PendingOther(KeepAliveNotifySignalHandle),
    Loaded(Arc<T>),
    Error(MetaLoadError),
}

impl MetadataManager {
    pub fn new(http_client: HttpClientProvider, directory: Arc<Path>) -> Self {
        Self {
            states: Mutex::new(MetadataManagerStates::default()),

            version_manifest_cache: directory.join("version_manifest.json").into(),
            mojang_java_runtimes_cache: directory.join("mojang_java_runtimes.json").into(),
            fabric_loader_manifest_cache: directory.join("fabric_loader_manifest.json").into(),
            neoforge_installer_maven_cache: directory.join("neoforge_installer_maven.xml").into(),
            forge_installer_maven_cache: directory.join("forge_installer_maven.xml").into(),
            metadata_cache: directory,

            expiring: Default::default(),
            per_host_semaphore: Default::default(),

            http_client,
        }
    }

    pub fn clear(&self) {
        *self.states.lock() = MetadataManagerStates::default();
        for expiring in self.expiring.values() {
            expiring.lock().clear();
        }
    }

    pub fn next_expiry(&self) -> Option<Instant> {
        self.expiring
            .values()
            .filter_map(|queue| queue.lock().front().map(|(expires_at, _)| *expires_at))
            .min()
    }

    pub fn expire(&self) {
        let now = Instant::now();
        let mut expired_any = false;

        for expiring in self.expiring.values() {
            let mut expiring = expiring.lock();
            while let Some((expires_at, _)) = expiring.front() {
                if now > *expires_at {
                    expiring.pop_front();
                    expired_any = true;
                    continue;
                }
                break;
            }
        }

        if expired_any {
            self.prune_expired_states();
        }
    }

    fn prune_expired_states(&self) {
        fn prune_map<K, V>(map: &mut HashMap<K, MetaStateWrapper<V>>) {
            map.retain(|_, state| {
                if Arc::strong_count(state) > 1 {
                    return true;
                }
                let guard = state.lock();
                match &guard.load_state {
                    MetaLoadState::Pending(_) | MetaLoadState::PendingOther(_) => true,
                    MetaLoadState::Unloaded => false,
                    MetaLoadState::Loaded(_) | MetaLoadState::Error(_) => {
                        guard.keep_alive.as_ref().map(|h| h.is_alive()).unwrap_or(true)
                    },
                }
            });
        }

        fn prune_singleton<V>(state: &MetaStateWrapper<V>) {
            if Arc::strong_count(state) > 1 {
                return;
            }
            let mut guard = state.lock();
            let expired = matches!(guard.load_state, MetaLoadState::Loaded(_) | MetaLoadState::Error(_))
                && !guard.keep_alive.as_ref().map(|h| h.is_alive()).unwrap_or(true);
            if expired {
                guard.load_state = MetaLoadState::Unloaded;
                guard.keep_alive = None;
            }
        }

        let mut states = self.states.lock();
        prune_singleton(&states.minecraft_version_manifest);
        prune_singleton(&states.mojang_java_runtimes);
        prune_singleton(&states.fabric_loader_manifest);
        prune_singleton(&states.neoforge_installer_maven_manifest);
        prune_singleton(&states.forge_installer_maven_manifest);
        prune_map(&mut states.fabric_launch);
        prune_map(&mut states.version_info);
        prune_map(&mut states.assets_index);
        prune_map(&mut states.java_runtime_manifests);
        prune_map(&mut states.modrinth_search);
        prune_map(&mut states.modrinth_project_versions);
        prune_map(&mut states.modrinth_project);
        prune_map(&mut states.modrinth_projects);
        prune_map(&mut states.modrinth_versions);
        prune_map(&mut states.modrinth_changelogs);
        prune_map(&mut states.modrinth_version_v2_updates);
        prune_map(&mut states.modrinth_version_v3_updates);
        prune_map(&mut states.modrinth_versions_from_hashes);
        prune_map(&mut states.curseforge_search);
        prune_map(&mut states.curseforge_get_mod_files);
        prune_map(&mut states.curseforge_get_files);
        prune_map(&mut states.curseforge_changelogs);
        prune_map(&mut states.curseforge_fingerprints);
        prune_map(&mut states.curseforge_projects);
    }

    fn create_expiry_keepalive(&self, duration: ExpirationDuration) -> KeepAliveNotifySignalHandle {
        let keep_alive = KeepAliveNotifySignal::new();
        let handle = keep_alive.create_handle();
        self.expiring[duration].lock().push_back((Instant::now() + duration.duration(), keep_alive));
        handle
    }

    fn get_semaphore(&self, host: &str) -> Arc<Semaphore> {
        let mut per_host_semaphore = self.per_host_semaphore.lock();
        if let Some(semaphore) = per_host_semaphore.get(host).cloned() {
            return semaphore;
        }

        let semaphore = Arc::new(Semaphore::new(16));
        per_host_semaphore.insert(host.to_string(), semaphore.clone());
        semaphore
    }

    pub fn preload<I: MetadataItem>(&self, item: I) {
        let wrapper = item.state(&mut *self.states.lock());
        let mut wrapper = wrapper.lock();

        if wrapper.should_reload(false) {
            if item.expires() {
                wrapper.keep_alive = Some(self.create_expiry_keepalive(ExpirationDuration::Success));
            }

            let cache_file = item.cache_file(self);
            let semaphore = self.get_semaphore(item.host());
            wrapper.load_state = Self::inner_start_loading(&item, cache_file, semaphore, &self.http_client.client(), false);
        }
    }

    pub async fn fetch<I: MetadataItem>(&self, item: I) -> Result<Arc<<I as MetadataItem>::T>, MetaLoadError> {
        self.fetch_with_keepalive(item, false).await.0
    }

    pub async fn fetch_with_keepalive<I: MetadataItem>(&self, item: I, mut force_reload: bool) -> (Result<Arc<<I as MetadataItem>::T>, MetaLoadError>, Option<KeepAliveNotifySignalHandle>) {
        loop {
            if let Some(result) = self.fetch_with_keepalive_inner(&item, force_reload).await {
                return result;
            } else {
                force_reload = true;
            }
        }
    }

    pub async fn fetch_with_keepalive_inner<I: MetadataItem>(&self, item: &I, mut force_reload: bool) -> Option<(Result<Arc<<I as MetadataItem>::T>, MetaLoadError>, Option<KeepAliveNotifySignalHandle>)> {
        let state = item.state(&mut *self.states.lock());
        enum LoopAction<T> {
            Resolve(KeepAliveNotifySignal, JoinHandle<Result<Arc<T>, MetaLoadError>>),
            Wait(KeepAliveNotifySignalHandle),
        }
        loop {
            // This weird loop_action thing avoids async issues by ensuring the non-send lock goes out of scope
            let loop_action = {
                let mut wrapper = state.lock();

                // Code for testing automatic metadata reloading
                // if matches!(wrapper.load_state, MetaLoadState::Unloaded) && wrapper.failure_count == 0 {
                //     wrapper.load_state = MetaLoadState::Error(MetaLoadError::Error("Initial metadata failure".into()));
                //     wrapper.failure_count += 1;
                //     wrapper.keep_alive = Some(self.create_expiry_keepalive(ExpirationDuration::RetryError1));
                //     return Some((Err(MetaLoadError::Error("Initial metadata failure".into())), wrapper.keep_alive.clone()));
                // }

                if wrapper.should_reload(force_reload) {
                    let cache_file = item.cache_file(self);
                    let semaphore = self.get_semaphore(item.host());
                    wrapper.load_state = Self::inner_start_loading(item, cache_file, semaphore, &self.http_client.client(), force_reload);
                }
                force_reload = false;

                match &mut wrapper.load_state {
                    MetaLoadState::Unloaded => unreachable!(),
                    MetaLoadState::Pending(_) => {
                        let signal = KeepAliveNotifySignal::new();
                        let pending = std::mem::replace(&mut wrapper.load_state, MetaLoadState::PendingOther(signal.create_handle()));

                        let MetaLoadState::Pending(join_handle) = pending else {
                            unreachable!();
                        };
                        LoopAction::Resolve(signal, join_handle)
                    },
                    MetaLoadState::PendingOther(signal) => {
                        LoopAction::Wait(signal.clone())
                    },
                    MetaLoadState::Loaded(value) => {
                        return Some((Ok(Arc::clone(value)), wrapper.keep_alive.clone()));
                    },
                    MetaLoadState::Error(meta_load_error) => {
                        return Some((Err(meta_load_error.clone()), wrapper.keep_alive.clone()));
                    },
                }
            };

            match loop_action {
                LoopAction::Resolve(signal, join_handle) => {
                    let result = join_handle.await.map_err(MetaLoadError::from).flatten();
                    let mut wrapper = state.lock();

                    scopeguard::defer! {
                        drop(signal); // Signal other fetches waiting on us that they can try acquire the lock
                    }

                    match result {
                        Ok(value) => {
                            wrapper.load_state = MetaLoadState::Loaded(Arc::clone(&value));
                            wrapper.failure_count = 0;
                            if item.expires() {
                                wrapper.keep_alive = Some(self.create_expiry_keepalive(ExpirationDuration::Success));
                            }
                            return Some((Ok(value), wrapper.keep_alive.clone()));
                        },
                        Err(error) => {
                            wrapper.load_state = MetaLoadState::Error(error.clone());
                            if error.should_retry_error() {
                                wrapper.failure_count += 1;
                                if wrapper.failure_count == 1 {
                                    return None; // If first failure, immediately retry
                                } else if wrapper.failure_count == 2 {
                                    wrapper.keep_alive = Some(self.create_expiry_keepalive(ExpirationDuration::RetryError1));
                                } else if wrapper.failure_count == 3 {
                                    wrapper.keep_alive = Some(self.create_expiry_keepalive(ExpirationDuration::RetryError2));
                                } else if wrapper.failure_count == 4 {
                                    wrapper.keep_alive = Some(self.create_expiry_keepalive(ExpirationDuration::RetryError3));
                                } else {
                                    wrapper.keep_alive = Some(self.create_expiry_keepalive(ExpirationDuration::RetryError4));
                                }
                            } else {
                                wrapper.failure_count = 0;
                                wrapper.keep_alive = Some(self.create_expiry_keepalive(ExpirationDuration::Success));
                            };
                            return Some((Err(error), wrapper.keep_alive.clone()));
                        },
                    }
                },
                LoopAction::Wait(signal) => {
                    signal.await_notification().await;
                },
            }

        }
    }

    #[must_use]
    fn inner_start_loading<I: MetadataItem>(
        item: &I,
        cache_file: Option<impl AsRef<Path> + Send + Sync + 'static>,
        semaphore: Arc<Semaphore>,
        http_client: &reqwest::Client,
        force_reload: bool,
    ) -> MetaLoadState<I::T> {
        log::debug!("Loading metadata {:?}", item);

        if item.host() == schema::curseforge::CURSEFORGE_API_HOST && !schema::curseforge::curseforge_enabled() {
            return MetaLoadState::Error(MetaLoadError::Error("CurseForge is not available in this build".into()));
        }

        let request = item.request(http_client);
        let expected_hash = item.data_hash().and_then(|sha1| {
            let mut expected_hash = [0u8; 20];
            hex::decode_to_slice(sha1.as_str(), &mut expected_hash).ok()?;
            Some(expected_hash)
        });
        let disk_cache_ttl = if force_reload { None } else { item.disk_cache_ttl() };
        let join_handle = tokio::task::spawn(async move {
            // Only read the disk cache upfront when a fresh TTL or exact content hash can satisfy
            // the request without hitting the network. Stale fallbacks are loaded lazily on error.
            if let Some(cache_file) = &cache_file
                && (expected_hash.is_some() || disk_cache_ttl.is_some())
            {
                let cache_path = cache_file.as_ref().to_owned();
                let cached = tokio::task::spawn_blocking(move || {
                    if let Some(ttl) = disk_cache_ttl
                        && expected_hash.is_none()
                    {
                        let is_fresh = std::fs::metadata(&cache_path)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|modified| modified.elapsed().ok())
                            .is_some_and(|age| age <= ttl);
                        if !is_fresh {
                            return None;
                        }
                    }
                    let Ok(file) = std::fs::read(&cache_path) else {
                        return None;
                    };
                    if let Some(expected_hash) = &expected_hash {
                        let actual_hash = Sha1::digest(&file);
                        if expected_hash != &*actual_hash {
                            log::info!("Sha1 mismatch for {:?}, downloading file again...", cache_path);
                            return None;
                        }
                    }
                    match I::deserialize(&file) {
                        Ok(meta) => Some(meta),
                        Err(error) => {
                            log::warn!(
                                "Error parsing cached metadata file for {:?}, downloading file again... {}",
                                cache_path,
                                error
                            );
                            None
                        },
                    }
                })
                .await
                .unwrap();
                if let Some(meta) = cached {
                    return Ok(Arc::new(meta));
                }
            }

            let mut result: Result<Arc<I::T>, MetaLoadError> = async {
                let permit = semaphore.acquire().await;
                let response = request.send().await?;
                drop(permit);

                let status = response.status();
                if status != StatusCode::OK {
                    if status == StatusCode::BAD_REQUEST {
                        if let Ok(bytes) = response.bytes().await {
                            #[derive(Deserialize)]
                            struct ErrorMessages {
                                error: Arc<str>,
                                description: Option<Arc<str>>,
                            }
                            if let Ok(error_messages) = serde_json::from_slice::<ErrorMessages>(&bytes) {
                                if let Some(description) = error_messages.description {
                                    return Err(MetaLoadError::ErrorWithDescription(error_messages.error, description));
                                } else {
                                    return Err(MetaLoadError::Error(error_messages.error));
                                }
                            }
                        }
                    }

                    return Err(MetaLoadError::NonOK(status.as_u16()));
                }

                let bytes = response.bytes().await?;

                let (meta, processed_bytes): (I::T, Vec<u8>) = if bytes.len() > 32 * 1024 {
                    tokio::task::spawn_blocking(move || -> Result<(I::T, Vec<u8>), MetaLoadError> {
                        let processed = I::post_process_download(&bytes)?;
                        let meta: I::T = I::deserialize(&processed)?;
                        if let Some(expected_hash) = &expected_hash {
                            let actual_hash = Sha1::digest(&*processed);
                            if expected_hash != &*actual_hash {
                                return Err(MetaLoadError::InvalidHash);
                            }
                        }
                        Ok((meta, processed.into_owned()))
                    })
                    .await
                    .map_err(MetaLoadError::from)??
                } else {
                    let processed = I::post_process_download(&bytes)?;
                    let meta: I::T = I::deserialize(&processed)?;
                    if let Some(expected_hash) = &expected_hash {
                        let actual_hash = Sha1::digest(&*processed);
                        if expected_hash != &*actual_hash {
                            return Err(MetaLoadError::InvalidHash);
                        }
                    }
                    (meta, processed.into_owned())
                };

                if let Some(cache_file) = &cache_file {
                    let cache_path = cache_file.as_ref().to_owned();
                    tokio::task::spawn_blocking(move || {
                        let _ = crate::fs::write_atomic(&cache_path, &processed_bytes);
                    });
                }

                Ok(Arc::new(meta))
            }
            .await;

            if let Err(error) = &result {
                let file_fallback = if let Some(cache_file) = &cache_file
                    && expected_hash.is_none()
                {
                    let cache_path = cache_file.as_ref().to_owned();
                    tokio::task::spawn_blocking(move || {
                        let file = std::fs::read(&cache_path).ok()?;
                        I::deserialize(&file).ok().map(Arc::new)
                    })
                    .await
                    .ok()
                    .flatten()
                } else {
                    None
                };

                if let Some(file_fallback) = file_fallback {
                    log::warn!(
                        "Error while fetching metadata {:?}, using file fallback: {error:?}",
                        std::any::type_name::<I::T>()
                    );
                    result = Ok(file_fallback);
                } else {
                    log::error!("Error while fetching metadata {:?}: {error:?}", std::any::type_name::<I::T>());
                }
            }

            result
        });

        MetaLoadState::Pending(join_handle)
    }
}
