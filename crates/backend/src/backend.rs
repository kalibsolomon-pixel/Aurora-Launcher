use std::{
    collections::HashMap, ffi::OsStr, path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant, SystemTime}
};

use auth::{
    authenticator::{Authenticator, MsaAuthorizationError, XboxAuthenticateError},
    credentials::{AccountCredentials, AUTH_STAGE_COUNT},
    models::MinecraftAccessToken,
    secret::{PlatformSecretStorage, SecretStorageError},
    serve_redirect::{self, ProcessAuthorizationError},
};
use bridge::{
    handle::{BackendHandle, BackendReceiver, FrontendHandle}, install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath}, instance::{ContentFolder, ContentType, InstanceContentSummary, InstanceID, ModpackFile, ModpackFilePath, ModpackFileSource}, manual_download::ManualCurseforgeDownload, message::{EmbeddedOrRaw, MessageToFrontend}, modal_action::{ModalAction, ModalActionVisitUrl, ProgressTracker, ProgressTrackerFinishType}, quit::QuitCoordinator, safe_path::SafePath
};
use bridge::message::{DownloadSession, GameplayControl};
use image::ImageFormat;
use indexmap::IndexSet;
use parking_lot::{Mutex, RwLock};
use reqwest::{StatusCode, redirect::Policy};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use schema::{auxiliary::AuxiliaryContentMeta, backend_config::{BackendConfig, ProxyConfig}, content::{ContentInstallReason, ContentSource}, curseforge::{CachedCurseforgeFileInfo, CurseforgeGetFilesRequest}, instance::InstanceConfiguration, loader::Loader, minecraft_profile::MinecraftProfileResponse};
use strum::IntoEnumIterator;
use tokio::sync::{OnceCell, Semaphore, mpsc::Receiver};
use ustr::Ustr;
use uuid::Uuid;

use crate::{
    account::{BackendAccountInfo, MinecraftLoginInfo}, curseforge_manual_download::ManualCurseforgeDownloadSession, directories::LauncherDirectories, id_slab::IdSlab, instance::Instance, launch::Launcher, metadata::{items::{CurseforgeGetFilesMetadataItem, CurseforgeProjectItem}, manager::MetadataManager}, mod_metadata::ModMetadataManager, persistent::Persistent, server_list_pinger::ServerListPinger, skin_manager::SkinManager
};

struct HttpClientConfig {
    user_agent: String,
    proxy_config: ProxyConfig,
    proxy_password: Option<String>,
}

#[derive(Clone)]
pub struct HttpClientProvider {
    config: Arc<RwLock<HttpClientConfig>>,
    client: Arc<RwLock<Option<reqwest::Client>>>,
    redirecting: Arc<RwLock<Option<reqwest::Client>>>,
    paced: Arc<RwLock<Option<reqwest::Client>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HttpProfile {
    SameOrigin,
    Redirecting,
    PacedDownload,
}

impl HttpProfile {
    pub(crate) fn configure_http2(self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        if self == Self::PacedDownload {
            // Limit read-ahead on the wire as well as pacing consumption of response chunks.
            // A separate connection pool keeps unrelated metadata and sign-in requests responsive.
            builder
                .http2_adaptive_window(false)
                .http2_initial_stream_window_size(32 * 1024)
                .http2_initial_connection_window_size(65_535)
                .http2_max_frame_size(16 * 1024)
        } else {
            // Keep adaptive_window off so hyper does not reset initial windows back to 65 KiB.
            builder
                .http2_adaptive_window(false)
                .http2_initial_stream_window_size(4 * 1024 * 1024)
                .http2_initial_connection_window_size(16 * 1024 * 1024)
                .http2_max_frame_size(128 * 1024)
        }
    }
}

/// One shared rustls config across SameOrigin, Redirecting, and PacedDownload pools so
/// root certificates are built once and TLS 1.3 session tickets are reused across pools.
fn shared_tls_config() -> rustls::ClientConfig {
    static TLS_CONFIG: std::sync::OnceLock<rustls::ClientConfig> = std::sync::OnceLock::new();
    TLS_CONFIG
        .get_or_init(|| {
            let mut root_store = rustls::RootCertStore::empty();
            root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = rustls::crypto::CryptoProvider::get_default()
                .cloned()
                .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
            let mut tls = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("valid default TLS protocol versions")
                .with_root_certificates(root_store)
                .with_no_client_auth();
            tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
            tls
        })
        .clone()
}

impl HttpClientProvider {
    pub fn create(user_agent: &str, proxy_config: &ProxyConfig, proxy_password: Option<&str>) -> Self {
        Self {
            config: Arc::new(RwLock::new(HttpClientConfig {
                user_agent: user_agent.to_owned(),
                proxy_config: proxy_config.clone(),
                proxy_password: proxy_password.map(str::to_owned),
            })),
            client: Arc::new(RwLock::new(None)),
            redirecting: Arc::new(RwLock::new(None)),
            paced: Arc::new(RwLock::new(None)),
        }
    }

    pub fn update(&self, user_agent: &str, proxy_config: &ProxyConfig, proxy_password: Option<&str>) {
        *self.config.write() = HttpClientConfig {
            user_agent: user_agent.to_owned(),
            proxy_config: proxy_config.clone(),
            proxy_password: proxy_password.map(str::to_owned),
        };
        *self.client.write() = None;
        *self.redirecting.write() = None;
        *self.paced.write() = None;
    }

    fn build_one(config: &HttpClientConfig, profile: HttpProfile) -> reqwest::Client {
        const MAX_REDIRECT_COUNT: usize = 5;
        let proxy_url = config.proxy_config.to_url(config.proxy_password.as_deref());

        let mut builder = profile
            .configure_http2(reqwest::ClientBuilder::new())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(96)
            .pool_idle_timeout(Duration::from_secs(45))
            .http2_keep_alive_interval(Duration::from_secs(30))
            .http2_keep_alive_while_idle(false)
            .use_preconfigured_tls(shared_tls_config())
            .user_agent(&config.user_agent);

        builder = if profile != HttpProfile::SameOrigin {
            builder.redirect(Policy::limited(MAX_REDIRECT_COUNT))
        } else {
            builder.redirect(Policy::custom(|attempt| {
                if attempt.previous().len() > MAX_REDIRECT_COUNT {
                    return attempt.error("Too many redirects");
                }

                if let Some(last) = attempt.previous().last() {
                    let from = attempt.url().host_str().unwrap_or(attempt.url().as_str());
                    let to = last.host_str().unwrap_or(last.as_str());
                    if from != to {
                        let error_message = format!("Cross-origin redirect not allowed ({} to {})", from, to);
                        return attempt.error(error_message);
                    }
                }

                attempt.follow()
            }))
        };

        if let Some(proxy_url) = &proxy_url {
            if let Ok(proxy) = reqwest::Proxy::all(proxy_url) {
                let proxy = proxy.no_proxy(reqwest::NoProxy::from_env());
                builder = builder.proxy(proxy);
                log::info!(
                    "Proxy configured: {}://{}:{}",
                    config.proxy_config.protocol.scheme(),
                    config.proxy_config.host,
                    config.proxy_config.port
                );
            } else {
                log::warn!("Failed to parse proxy URL, proceeding without proxy");
            }
        }

        builder.build().expect("Failed to build HTTP client")
    }

    pub fn client(&self) -> reqwest::Client {
        self.cached(HttpProfile::SameOrigin)
    }

    pub fn redirecting(&self) -> reqwest::Client {
        self.cached(HttpProfile::Redirecting)
    }

    fn cached(&self, profile: HttpProfile) -> reqwest::Client {
        let slot = match profile {
            HttpProfile::SameOrigin => &self.client,
            HttpProfile::Redirecting => &self.redirecting,
            HttpProfile::PacedDownload => &self.paced,
        };
        if let Some(existing) = slot.read().as_ref() {
            return existing.clone();
        }
        slot.write().get_or_insert_with(|| Self::build_one(&self.config.read(), profile)).clone()
    }
}

pub fn start(runtime: tokio::runtime::Runtime, launcher_dir: PathBuf, send: FrontendHandle, self_handle: BackendHandle, recv: BackendReceiver, quit_handler: QuitCoordinator) {
    let directories = Arc::new(LauncherDirectories::new(launcher_dir));

    // Read small JSON files needed for immediate frontend bootstrap, then hand off all heavy
    // initialization (TLS cert store, 256-shard ModMetadataManager, instance folder scan, watchers)
    // to the Tokio runtime so GPUI opens the main window immediately without blocking.
    let account_info = Persistent::<BackendAccountInfo>::load(directories.accounts_json.clone());
    send.send(account_info.get_loaded().create_update_message());

    runtime.spawn(async move {
        let dirs_for_cache = Arc::clone(&directories);
        let gameplay = Arc::<aurora::gameplay::Gameplay>::default();
        let cache_gameplay = gameplay.clone();
        let init_handle = tokio::task::spawn_blocking(move || {
            crate::verify_cache::init(dirs_for_cache.root_launcher_dir.join("cache").join("verified_sha1.bin"));
            let _ = std::fs::create_dir_all(&dirs_for_cache.instances_dir);
            let mut config: Persistent<BackendConfig> = Persistent::load(dirs_for_cache.config_json.clone());
            if config.get().sync_groups.is_empty() {
                config.modify(|config| {
                    config.migrate_sync_targets("All instances");
                });
            }
            let mod_metadata_manager = ModMetadataManager::load(
                dirs_for_cache.content_meta_dir.clone(),
                dirs_for_cache.content_library_dir.clone(),
                cache_gameplay,
            );
            (config, mod_metadata_manager)
        });

        let secret_storage = Arc::new(OnceCell::new());
        let (mut config, mod_metadata_manager) = init_handle.await.expect("Backend bootstrap panicked");
        let proxy_config = config.get().proxy.clone();
        let proxy_password: Option<String> = if proxy_config.enabled && proxy_config.auth_enabled {
            match secret_storage.get_or_init(PlatformSecretStorage::new).await {
                Ok(storage) => match storage.read_proxy_password().await {
                    Ok(password) => password,
                    Err(e) => {
                        log::warn!("Failed to read proxy password from keyring: {:?}", e);
                        None
                    }
                },
                Err(e) => {
                    log::warn!("Failed to initialize secret storage: {:?}", e);
                    None
                }
            }
        } else {
            None
        };

        let http_client_provider = HttpClientProvider::create(&*schema::USER_AGENT, &proxy_config, proxy_password.as_deref());

        let meta = Arc::new(MetadataManager::new(
            http_client_provider.clone(),
            directories.metadata_dir.clone(),
        ));

        // Event-driven 250ms debounce over raw `notify::RecommendedWatcher`: avoids spawning
        // `notify_debouncer_full`'s dedicated polling OS thread and its `FileIdMap` cache.
        let (raw_tx, raw_rx) = tokio::sync::mpsc::channel::<notify::Result<notify::Event>>(256);
        let (watcher_tx, watcher_rx) = tokio::sync::mpsc::channel::<Result<Vec<notify::Event>, Vec<notify::Error>>>(64);
        tokio::task::spawn(debounce_fs_events(raw_rx, watcher_tx));
        let watcher = notify::recommended_watcher(move |event| {
            let _ = raw_tx.try_send(event);
        })
        .unwrap();

        let state_instances = BackendStateInstances {
            instances: IdSlab::default(),
            instances_generation: 0,
            download_session: None,
        };

        let mut state_file_watching = BackendStateFileWatching {
            watcher,
            watching: HashMap::new(),
            watch_target_to_path: HashMap::new(),
            symlink_src_to_links: Default::default(),
            symlink_link_to_src: Default::default(),
        };
        state_file_watching.watch_filesystem(directories.root_launcher_dir.clone(), WatchTarget::RootDir);

        let state = BackendState {
            self_handle,
            send,
            http_client_provider,
            meta: Arc::clone(&meta),
            instance_state: Arc::new(RwLock::new(state_instances)),
            file_watching: Arc::new(RwLock::new(state_file_watching)),
            directories: Arc::clone(&directories),
            launcher: Launcher::new(meta, directories, gameplay.clone()),
            mod_metadata_manager: Arc::new(mod_metadata_manager),
            account_info: Arc::new(RwLock::new(account_info)),
            config: Arc::new(Mutex::new(config)),
            secret_storage,
            login_semaphore: Arc::new(Semaphore::new(1)),
            maintenance: Semaphore::new(1),
            benchmarking: Default::default(),
            cached_minecraft_profiles: Default::default(),
            skin_manager: Default::default(),
            server_list_pinger: Arc::new(ServerListPinger::new()),
            quit_coordinator: quit_handler,
            should_quit: AtomicBool::new(false),
            content_install_semaphore: Semaphore::new(32),
            gameplay,
            manual_curseforge_downloads: ManualCurseforgeDownloadSession::default(),
            discord_rpc: crate::discord_rpc::DiscordRpcManager::new(),
        };

        log::debug!("Doing initial backend load");
        state.publish_java_launch_defaults();
        state.publish_competitive_preferences(None);
        state.load_all_instances().await;
        state.sync_discord_presence();
        state.start(recv, watcher_rx).await;
    });

    std::mem::forget(runtime);
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum WatchTarget {
    RootDir,
    InstancesDir,
    InvalidInstanceDir,
    InstanceDir { id: InstanceID },
    InstanceDotMinecraftDir { id: InstanceID },
    InstanceWorldDir { id: InstanceID },
    InstanceSavesDir { id: InstanceID },
    InstanceContentDir { id: InstanceID, folder: ContentFolder },
    SkinLibraryDir,
    ManualCurseForgeDownloadDirectory { session_id: usize },
}

pub struct BackendStateInstances {
    pub instances: IdSlab<Instance>,
    pub instances_generation: usize,
    download_session: Option<DownloadSession>,
}

fn download_session(
    previous: Option<DownloadSession>,
    config: schema::backend_config::CompetitiveConfig,
    playing: bool,
    request: Option<DownloadSession>,
) -> Option<DownloadSession> {
    if !playing || !config.enabled {
        return None;
    }
    let saved = config.download_limit;
    let mut session = previous.filter(|old| old.saved == saved).unwrap_or_else(|| DownloadSession {
        id: uuid::Uuid::new_v4(),
        saved,
        current: saved,
    });
    if let Some(edit) = request.filter(|edit| edit.id == session.id) {
        session.current = edit.current;
    }
    Some(session)
}

pub struct BackendStateFileWatching {
    watcher: notify::RecommendedWatcher,
    watching: HashMap<Arc<Path>, WatchTarget>,
    watch_target_to_path: HashMap<WatchTarget, Arc<Path>>,
    symlink_src_to_links: HashMap<Arc<Path>, IndexSet<Arc<Path>>>,
    symlink_link_to_src: HashMap<Arc<Path>, Arc<Path>>,
}

fn gameplay_limits(config: schema::backend_config::CompetitiveConfig, playing: bool) -> aurora::gameplay::Limits {
    if !playing || !config.enabled {
        return Default::default();
    }
    aurora::gameplay::Limits {
        competitive_active: true,
        quiet_launcher: config.quiet_launcher,
        defer_network: config.defer_network,
        pause_new_downloads: config.download_limit == schema::backend_config::DownloadLimit::AfterPlay,
        download_kbps: config.download_limit.kbps(),
    }
}

async fn run_with_gameplay_controls(
    receiver: &mut BackendReceiver,
    work: impl Future<Output = ()>,
    mut change: impl FnMut(GameplayControl),
    mut check_processes: impl FnMut(),
) {
    let mut work = std::pin::pin!(work);
    let mut next_check = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        tokio::select! {
            biased;
            _ = &mut work => return,
            _ = tokio::time::sleep_until(next_check) => {
                check_processes();
                next_check = tokio::time::Instant::now() + Duration::from_secs(1);
            }
            Some(settings) = receiver.competitive_change() => change(settings),
        }
    }
}

#[cfg(test)]
mod gameplay_tests {
    use super::{
        DownloadSession, GameplayControl, HttpProfile, download_session, gameplay_limits, run_with_gameplay_controls,
    };
    use bridge::message::MessageToBackend;
    use schema::backend_config::{CompetitiveConfig, DownloadLimit};
    use std::time::Duration;

    #[tokio::test]
    async fn unpack_keeps_the_archive_on_cancel_error_or_a_source_change() {
        use aurora::gameplay::{Gameplay, Limits};
        use bridge::modal_action::ModalAction;
        use std::fs;

        let root = std::env::temp_dir().join(format!("aurora-unpack-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let archive = root.join("sample.mrpack");
        let _cleanup = scopeguard::guard((), |_| {
            let _ = fs::remove_file(&archive);
            let _ = fs::remove_dir(&root);
        });
        fs::write(&archive, b"selected").unwrap();
        let expected = crate::fs::get_sha1_hash(&archive).unwrap();
        let action = ModalAction::default();
        let mode = Gameplay::default();
        mode.set_limits(Limits {
            pause_new_downloads: true,
            ..Default::default()
        });
        let mut queued = std::pin::pin!(action.cancellable_download(mode.begin_download()));
        assert!(futures::poll!(&mut queued).is_pending());
        action.request_cancel.cancel();
        assert!(queued.await.is_none());
        super::finish_unpack(&action, &root, &archive, expected, || panic!("cancelled")).unwrap();
        assert_eq!(fs::read(&archive).unwrap(), b"selected");

        let failed = ModalAction::default();
        failed.set_finished_with_error("Download failed".into());
        super::finish_unpack(&failed, &root, &archive, expected, || panic!("failed")).unwrap();
        let ready = ModalAction::default();
        let unpack = |copy| super::finish_unpack(&ready, &root, &archive, expected, copy);
        assert!(unpack(|| Err(std::io::Error::other("copy failed"))).is_err());
        assert_eq!(fs::read(&archive).unwrap(), b"selected");
        assert!(super::finish_unpack(&ready, &root, &archive, expected, || fs::write(&archive, b"new")).is_err());
        assert!(super::finish_unpack(&ready, &root, &archive, expected, || panic!("replaced")).is_err());
        assert_eq!(fs::read(&archive).unwrap(), b"new");
        let current = crate::fs::get_sha1_hash(&archive).unwrap();
        super::finish_unpack(&ready, &root, &archive, current, || Ok(())).unwrap();
        assert!(!archive.exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quiet_staging_keeps_the_last_override_and_never_links_the_original() {
        use super::{BackendState, PrelaunchModCopy, PrelaunchModCopySource};
        use aurora::gameplay::{Gameplay, Limits};
        use bridge::modal_action::ModalAction;
        use std::fs;

        let root = std::env::temp_dir().join(format!("aurora-stage-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let original = root.join("original");
        let staged = root.join("staged");
        let _cleanup = scopeguard::guard((), |_| {
            for path in ["player.jar", "pack.jar", "nested/child.jar"] {
                let _ = fs::remove_file(staged.join(path));
            }
            let _ = fs::remove_file(original.join("player.jar"));
            let _ = fs::remove_dir(staged.join("nested"));
            let _ = fs::remove_dir(&staged);
            let _ = fs::remove_dir(&original);
            let _ = fs::remove_dir(&root);
        });
        fs::create_dir(&original).unwrap();
        fs::create_dir(&staged).unwrap();
        fs::write(original.join("player.jar"), b"original").unwrap();
        let mode = Gameplay::default();
        let tracker = ModalAction::default().push_tracker("Copy".into());
        let builtin = |path: &str, data: &[u8]| PrelaunchModCopy {
            path: path.into(),
            source: PrelaunchModCopySource::FromBytes { bytes: data.into() },
        };
        for quiet_launcher in [true, false] {
            mode.set_limits(Limits {
                quiet_launcher,
                ..Default::default()
            });
            let copies = vec![
                PrelaunchModCopy {
                    path: "player.jar".into(),
                    source: PrelaunchModCopySource::FromOriginalMods,
                },
                builtin("pack.jar", b"first"),
                builtin("nested/child.jar", b"child"),
                builtin("pack.jar", b"last"),
            ];
            tracker.set_count(0);
            mode.run_file_work_in_place(|parallel| {
                assert_eq!(parallel, !quiet_launcher);
                BackendState::apply_copies_to_mods_dir_static(&root, &original, copies, &staged, &tracker, parallel)
                    .unwrap();
            })
            .await;
            assert_eq!(tracker.get(), (3, 3));
            assert_eq!(fs::read(staged.join("nested/child.jar")).unwrap(), b"child");
            assert_eq!(fs::read(staged.join("pack.jar")).unwrap(), b"last");
            assert_eq!(fs::read(staged.join("player.jar")).unwrap(), b"original");
            fs::write(staged.join("player.jar"), b"changed during play").unwrap();
            assert_eq!(fs::read(original.join("player.jar")).unwrap(), b"original");
        }
    }

    #[tokio::test]
    async fn slow_download_accepts_live_limits_without_reordering_regular_work() {
        let (mut receiver, send, _, _) = bridge::handle::create_pair();
        let mode = aurora::gameplay::Gameplay::default();
        let mut config = CompetitiveConfig {
            enabled: true,
            ..Default::default()
        };
        mode.set_limits(gameplay_limits(config, true));
        send.send(MessageToBackend::Sleep5s);
        config.download_limit = DownloadLimit::Kbps250;
        send.send(MessageToBackend::GameplayControl(GameplayControl::Save(config)));
        config.download_limit = DownloadLimit::Unlimited;
        send.send(MessageToBackend::GameplayControl(GameplayControl::Save(config)));
        let mut changes = Vec::new();
        let slow_download = run_with_gameplay_controls(
            &mut receiver,
            mode.pace(1_250_000),
            |control| {
                let GameplayControl::Save(settings) = control else {
                    panic!("unexpected session change")
                };
                changes.push(settings);
                mode.set_limits(gameplay_limits(settings, true));
            },
            || {},
        );
        tokio::time::timeout(Duration::from_secs(2), slow_download).await.unwrap();
        assert_eq!(changes, [config]);
        assert!(mode.quiet());
        assert!(matches!(receiver.try_recv(), Some(MessageToBackend::Sleep5s)));
        assert!(receiver.try_recv().is_none());
    }

    #[tokio::test]
    async fn exit_detection_during_a_blocked_handler_releases_the_download_queue() {
        let (mut receiver, _send, _, _) = bridge::handle::create_pair();
        let mode = aurora::gameplay::Gameplay::default();
        let config = CompetitiveConfig {
            enabled: true,
            ..Default::default()
        };
        mode.set_limits(gameplay_limits(config, true));
        let _transfer = mode.begin_download().await;
        let waiting = run_with_gameplay_controls(
            &mut receiver,
            async {
                let _next = mode.begin_download().await;
            },
            |_| panic!("no changes expected"),
            || {
                mode.set_limits(gameplay_limits(config, false));
            },
        );
        tokio::time::timeout(Duration::from_secs(3), waiting).await.unwrap();
        assert!(!mode.downloads_limited());
    }

    #[tokio::test]
    async fn session_speed_resumes_a_waiting_download_without_changing_future_games() {
        let config = CompetitiveConfig {
            enabled: true,
            download_limit: DownloadLimit::AfterPlay,
            ..Default::default()
        };
        let session = download_session(None, config, true, None).unwrap();
        let mode = aurora::gameplay::Gameplay::default();
        mode.set_limits(gameplay_limits(config, true));
        let (mut receiver, send, _, _) = bridge::handle::create_pair();
        let edit = DownloadSession {
            current: DownloadLimit::Kbps500,
            ..session
        };
        send.send(MessageToBackend::GameplayControl(GameplayControl::SessionLimit(edit)));
        let mut active = Some(session);
        let wait = run_with_gameplay_controls(
            &mut receiver,
            async {
                let _permit = mode.begin_download().await;
            },
            |control| {
                let GameplayControl::SessionLimit(request) = control else {
                    panic!("unexpected save")
                };
                active = download_session(active, config, true, Some(request));
                let effective = CompetitiveConfig {
                    download_limit: active.unwrap().current,
                    ..config
                };
                mode.set_limits(gameplay_limits(effective, true));
            },
            || {},
        );
        tokio::time::timeout(Duration::from_secs(2), wait).await.unwrap();
        assert_eq!(active, Some(edit));
        let other = CompetitiveConfig {
            quiet_launcher: false,
            ..config
        };
        assert_eq!(download_session(active, other, true, None), active);
        assert_eq!(download_session(active, config, true, Some(session)), Some(session));
        let inactive = download_session(active, config, false, None);
        assert_eq!(inactive, None);
        let next = download_session(inactive, config, true, Some(edit)).unwrap();
        assert_ne!(next.id, edit.id);
        assert_eq!(next.current, DownloadLimit::AfterPlay);
        assert_eq!(download_session(active, CompetitiveConfig::default(), true, Some(edit)), None);
        let changed = CompetitiveConfig {
            download_limit: DownloadLimit::Mbps2,
            ..config
        };
        let saved = download_session(active, changed, true, Some(edit)).unwrap();
        assert_ne!(saved.id, session.id);
        assert_eq!(saved.current, DownloadLimit::Mbps2);
    }

    #[tokio::test]
    async fn settings_readback_sees_the_latest_competitive_change_first() {
        let (mut receiver, send, _, _) = bridge::handle::create_pair();
        let config = CompetitiveConfig {
            enabled: true,
            ..Default::default()
        };
        send.send(MessageToBackend::GameplayControl(GameplayControl::Save(config)));
        let (channel, _result) = tokio::sync::oneshot::channel();
        send.send(MessageToBackend::GetBackendConfiguration { channel });
        assert!(
            matches!(receiver.recv().await, Some(MessageToBackend::GameplayControl(GameplayControl::Save(saved))) if saved == config)
        );
        assert!(matches!(receiver.recv().await, Some(MessageToBackend::GetBackendConfiguration { .. })));
    }

    #[tokio::test]
    async fn paced_http2_advertises_a_small_receive_window() {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = HttpProfile::PacedDownload
            .configure_http2(reqwest::Client::builder().no_proxy().http2_prior_knowledge())
            .build()
            .unwrap();
        let request = client.get(format!("http://{address}/download")).send();
        let settings = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut preface = [0; 24];
            stream.read_exact(&mut preface).await.unwrap();
            assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
            let mut header = [0; 9];
            stream.read_exact(&mut header).await.unwrap();
            assert_eq!(header[3], 4); // SETTINGS
            let length = u32::from_be_bytes([0, header[0], header[1], header[2]]);
            assert_eq!(length % 6, 0);
            for _ in 0..length / 6 {
                let setting = stream.read_u16().await.unwrap();
                let value = stream.read_u32().await.unwrap();
                if setting == 4 {
                    // SETTINGS_INITIAL_WINDOW_SIZE
                    return value;
                }
            }
            panic!("client did not advertise a stream window");
        };
        tokio::select! {
            value = settings => assert_eq!(value, 32 * 1024),
            result = request => panic!("request ended before settings arrived: {result:?}"),
            _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("no HTTP/2 settings"),
        }
    }

    #[test]
    fn quick_play_filter_tracks_matching_games_without_affecting_solo_sessions() {
        use bridge::message::QuickPlayLaunch;

        let mut config = CompetitiveConfig {
            enabled: true,
            multiplayer_quick_play_only: true,
            ..Default::default()
        };
        let ordinary = None;
        let solo = Some(QuickPlayLaunch::Singleplayer("world".into()));
        let server = Some(QuickPlayLaunch::Multiplayer("localhost".into()));
        let realm = Some(QuickPlayLaunch::Realms("1".into()));
        let applies = |cfg: CompetitiveConfig, target: &Option<QuickPlayLaunch>| {
            cfg.applies_to(target.as_ref().is_some_and(QuickPlayLaunch::is_multiplayer))
        };
        assert!(!applies(config, &ordinary));
        assert!(!applies(config, &solo));
        assert!(applies(config, &server));
        assert!(applies(config, &realm));
        let mut games = vec![solo, server, realm];
        for expected in [true, true, false] {
            let selected = games.iter().any(|target| applies(config, target));
            assert_eq!(gameplay_limits(config, selected).competitive_active, expected);
            games.pop();
        }
        config.multiplayer_quick_play_only = false;
        assert!(applies(config, &ordinary));
    }

    #[test]
    fn mode_requires_both_opt_in_and_a_game() {
        let mut config = CompetitiveConfig::default();
        assert_eq!(gameplay_limits(config, true), Default::default());
        config.enabled = true;
        assert_eq!(gameplay_limits(config, false), Default::default());
        let limits = gameplay_limits(config, true);
        assert!(limits.quiet_launcher && limits.defer_network);
        assert_eq!(limits.download_kbps.unwrap().get(), 1_000);
        config.download_limit = DownloadLimit::AfterPlay;
        let waiting = gameplay_limits(config, true);
        assert!(waiting.pause_new_downloads);
        assert_eq!(waiting.download_kbps.unwrap().get(), 250);
        assert!(!gameplay_limits(config, false).pause_new_downloads);
        config.download_limit = DownloadLimit::Kbps250;
        assert_eq!(gameplay_limits(config, true).download_kbps.unwrap().get(), 250);
        config.download_limit = DownloadLimit::Unlimited;
        config.defer_network = false;
        let limits = gameplay_limits(config, true);
        assert!(limits.quiet_launcher && !limits.defer_network);
        assert!(limits.download_kbps.is_none());
        config.quiet_launcher = false;
        assert!(gameplay_limits(config, true).competitive_active);
        assert!(!gameplay_limits(config, false).competitive_active);
    }
}

pub struct BackendState {
    pub self_handle: BackendHandle,
    pub send: FrontendHandle,
    pub http_client_provider: HttpClientProvider,
    pub meta: Arc<MetadataManager>,
    pub instance_state: Arc<RwLock<BackendStateInstances>>,
    pub file_watching: Arc<RwLock<BackendStateFileWatching>>,
    pub directories: Arc<LauncherDirectories>,
    pub launcher: Launcher,
    pub mod_metadata_manager: Arc<ModMetadataManager>,
    pub account_info: Arc<RwLock<Persistent<BackendAccountInfo>>>,
    pub config: Arc<Mutex<Persistent<BackendConfig>>>,
    pub secret_storage: Arc<OnceCell<Result<PlatformSecretStorage, SecretStorageError>>>,
    pub login_semaphore: Arc<Semaphore>,
    // Reserves filesystem changes against launch startup without holding instance state during disk I/O.
    pub(crate) maintenance: Semaphore,
    /// Instances an A/B benchmark currently owns; other changes to their mods and settings wait until it finishes.
    pub(crate) benchmarking: Mutex<FxHashSet<InstanceID>>,
    pub cached_minecraft_profiles: Arc<RwLock<FxHashMap<Uuid, CachedMinecraftProfile>>>,
    pub skin_manager: Arc<RwLock<SkinManager>>,
    pub server_list_pinger: Arc<ServerListPinger>,
    pub quit_coordinator: QuitCoordinator,
    pub should_quit: AtomicBool,
    pub content_install_semaphore: Semaphore,
    pub(crate) gameplay: Arc<aurora::gameplay::Gameplay>,
    pub manual_curseforge_downloads: ManualCurseforgeDownloadSession,
    pub discord_rpc: crate::discord_rpc::DiscordRpcManager,
}

pub struct CachedMinecraftProfile {
    pub profile: MinecraftProfileResponse,
    pub not_before: Instant,
    pub not_after: Instant,
}

impl CachedMinecraftProfile {
    pub fn new(profile: MinecraftProfileResponse) -> Self {
        let now = Instant::now();
        Self {
            profile,
            not_before: now,
            not_after: now + Duration::from_mins(30)
        }
    }

    pub fn is_valid(&self, now: Instant) -> bool {
        now >= self.not_before && now < self.not_after
    }
}

impl aurora::gameplay::DownloadClient for HttpClientProvider {
    fn for_download(&self, limited: bool) -> reqwest::Client {
        if limited {
            self.cached(HttpProfile::PacedDownload)
        } else {
            self.redirecting()
        }
    }
}

impl BackendState {
    pub async fn create_manual_curseforge_download_session(&self, files: Vec<ManualCurseforgeDownload>) {
        self.manual_curseforge_downloads.start(files, self).await;
    }

    async fn start(self, recv: BackendReceiver, watcher_rx: Receiver<Result<Vec<notify::Event>, Vec<notify::Error>>>) {
        log::info!("Starting backend");

        if option_env!("PANDORA_UPDATE_PUBKEY").is_some() {
            tokio::task::spawn(crate::update::check_for_updates(self.http_client_provider.redirecting(), self.send.clone()));
        }

        Arc::new(self).handle(recv, watcher_rx).await;
    }

    pub async fn load_all_instances(&self) {
        log::info!("Loading all instances");

        self.file_watching.write().watch_filesystem(self.directories.instances_dir.clone(), WatchTarget::InstancesDir);

        let instances_dir = self.directories.instances_dir.clone();
        let loaded = self.gameplay.run_file_work(move |parallel| {
            use rayon::prelude::*;
            let Ok(read_dir) = std::fs::read_dir(&instances_dir) else {
                return Vec::new();
            };

            let mut candidate_paths = Vec::new();
            for entry in read_dir {
                let Ok(entry) = entry else {
                    log::warn!("Error reading directory in instances folder: {:?}", entry.unwrap_err());
                    continue;
                };
                let path = entry.path();
                let Some(file_name) = path.file_name() else {
                    continue;
                };
                if file_name.as_encoded_bytes()[0] == b'.' {
                    continue;
                }
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if metadata.is_file() {
                    continue;
                }
                let mut time = SystemTime::UNIX_EPOCH;
                if let Ok(created) = metadata.created() {
                    time = time.max(created);
                }
                if let Ok(modified) = metadata.modified() {
                    time = time.max(modified);
                }
                candidate_paths.push((path, time));
            }

            let load_one = |(path, mut time): (PathBuf, SystemTime)| {
                let mut options_txt = path.join(".minecraft");
                options_txt.push("options.txt");
                if let Ok(metadata) = options_txt.metadata() {
                    if let Ok(created) = metadata.created() {
                        time = time.max(created);
                    }
                    if let Ok(modified) = metadata.modified() {
                        time = time.max(modified);
                    }
                }
                let loaded = Instance::load_from_folder(&path);
                (path, time, loaded)
            };

            // Avoid spinning up the Rayon thread pool for small instance libraries.
            let mut results: Vec<(PathBuf, SystemTime, Result<Instance, crate::instance::InstanceLoadError>)> =
                if parallel && candidate_paths.len() > 8 {
                    crate::ensure_rayon_pool();
                    candidate_paths.into_par_iter().map(load_one).collect()
                } else {
                    candidate_paths.into_iter().map(load_one).collect()
                };

            results.sort_by_key(|(_, time, _)| *time);
            results
        })
        .await
        .unwrap_or_default();

        for (path, _, loaded) in loaded {
            let instance_id = self.register_loaded_instance(&path, loaded, true, false);
            if instance_id.is_none() {
                self.file_watching.write().watch_filesystem(path.into(), WatchTarget::InvalidInstanceDir);
            }
        }
    }

    pub fn remove_instance(&self, id: InstanceID) {
        log::info!("Removing instance {id:?}");

        let mut instance_state = self.instance_state.write();

        if let Some(instance) = instance_state.instances.remove(id) {
            self.sync_gameplay(&mut instance_state);
            self.send.send(MessageToFrontend::InstanceRemoved { id });
            if instance.should_send_notifications() {
                self.send.send_info(format!("Instance '{}' removed", instance.name));
            }
        }
    }

    pub fn load_instance_from_path(&self, path: &Path, show_errors: bool, show_success: bool) -> Option<InstanceID> {
        let instance = Instance::load_from_folder(&path);
        self.register_loaded_instance(path, instance, show_errors, show_success)
    }

    fn register_loaded_instance(
        &self,
        path: &Path,
        instance: Result<Instance, crate::instance::InstanceLoadError>,
        show_errors: bool,
        show_success: bool,
    ) -> Option<InstanceID> {

        let instance_id = {
            let mut instance_state_guard = self.instance_state.write();
            let instance_state = &mut *instance_state_guard;

            let Ok(mut instance) = instance else {
                let mut removed = false;
                instance_state.instances.retain_mut(|existing| {
                    if &*existing.root_path == path {
                        self.send.send(MessageToFrontend::InstanceRemoved { id: existing.id});
                        removed = true;
                        false
                    } else {
                        true
                    }
                });

                if removed {
                    self.sync_gameplay(instance_state);
                }
                if show_errors || removed {
                    let error = instance.unwrap_err();
                    self.send.send_error(format!("Unable to load instance from {:?}:\n{}", &path, &error));
                    log::error!("Error loading instance: {:?}", &error);
                }

                return None;
            };

            for existing in instance_state.instances.iter_mut() {
                if &*existing.root_path != path {
                    continue;
                }

                existing.copy_basic_attributes_from(instance);
                existing.rewatch_directories(&mut self.file_watching.write());

                let _ = self.send.send(existing.create_modify_message());

                if show_success && existing.should_send_notifications() {
                    self.send.send_info(format!("Instance '{}' updated", existing.name));
                }

                return Some(existing.id);
            }

            let generation = instance_state.instances_generation;
            instance_state.instances_generation = instance_state.instances_generation.wrapping_add(1);

            let instance = instance_state.instances.insert(move |index| {
                let instance_id = InstanceID {
                    index,
                    generation,
                };
                instance.id = instance_id;
                instance
            });

            self.restore_mods_folder_if_stopped_with_check(instance, true);

            if show_success && instance.should_send_notifications() {
                self.send.send_success(format!("Instance '{}' created", instance.name));
            }
            let message = MessageToFrontend::InstanceAdded {
                id: instance.id,
                name: instance.name,
                icon: instance.icon.clone(),
                root_path: instance.resolve_real_root_path(),
                dot_minecraft_folder: instance.dot_minecraft_path.clone(),
                configuration: instance.configuration.get().clone(),
                playtime: instance.playtime(),
                worlds_state: instance.worlds_state.clone(),
                servers_state: instance.servers_state.clone(),
                content_states: enum_map::EnumMap::from_fn(|folder| {
                    instance.content_state[folder].load_state.clone()
                }),
            };
            self.send.send(message);

            instance.id
        };

        self.file_watching.write().watch_filesystem(path.into(), WatchTarget::InstanceDir { id: instance_id });
        Some(instance_id)
    }

    async fn handle(self: Arc<Self>, mut backend_recv: BackendReceiver, mut watcher_rx: Receiver<Result<Vec<notify::Event>, Vec<notify::Error>>>) {
        #[cfg(unix)]
        let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child()).unwrap();

        let started_at = Instant::now();
        let mut last_activity = started_at;
        // Give the startup working set time to settle. Never evict it repeatedly after input.
        const IDLE_TRIM_DELAY: Duration = Duration::from_secs(60);
        let mut trimmed = false;
        let mut last_tick = started_at;
        let mut last_housekeeping = started_at;
        let mut deferred = crate::backend_filesystem::DeferredScans::default();

        loop {
            if !self.gameplay.quiet() {
                deferred.resume(&self);
            }
            #[cfg(unix)]
            let signal_recv = signal.recv();
            #[cfg(not(unix))]
            let signal_recv = std::future::pending::<Option<()>>();

            // Wake at 1s while games/launches are active; when completely idle with no dirty caches
            // or pending metadata expiry, sleep indefinitely with zero timer wakeups.
            let next_wakeup: Option<Instant> = if self.has_active_work() {
                Some(last_tick + Duration::from_secs(1))
            } else {
                let mut earliest: Option<Instant> = None;
                let mut schedule = |at: Instant| {
                    earliest = Some(match earliest {
                        Some(cur) => cur.min(at),
                        None => at,
                    });
                };

                if !trimmed {
                    schedule(last_activity + IDLE_TRIM_DELAY);
                }

                if crate::verify_cache::is_dirty() || self.mod_metadata_manager.has_dirty_changes() {
                    schedule(last_tick + Duration::from_secs(15));
                }

                if let Some(expiry) = self.meta.next_expiry() {
                    schedule(expiry);
                }

                earliest
            };

            let tick_sleep = async {
                match next_wakeup {
                    Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                message = backend_recv.recv() => {
                    if let Some(message) = message {
                        last_activity = Instant::now();
                        self.service_gameplay(&mut backend_recv, self.handle_message(message)).await;
                    } else {
                        log::info!("Backend receiver has shut down");
                        break;
                    }
                },
                event = watcher_rx.recv() => {
                    if let Some(event) = event {
                        last_activity = Instant::now();
                        self.service_gameplay(&mut backend_recv, self.handle_filesystem(event, &mut deferred)).await;
                    } else {
                        log::info!("Backend filesystem has shut down");
                        break;
                    }
                },
                _ = signal_recv => {
                    last_activity = Instant::now();
                    self.check_child_processes(false);
                },
                _ = tick_sleep => {
                    last_tick = Instant::now();
                    // Keep exit detection and the close grace period responsive during quiet play.
                    let housekeeping = !self.gameplay.quiet() || last_housekeeping.elapsed() >= Duration::from_secs(15);
                    if housekeeping {
                        last_housekeeping = last_tick;
                    }
                    self.handle_tick(housekeeping);
                    if !trimmed && !self.has_active_work() && last_activity.elapsed() >= IDLE_TRIM_DELAY {
                        trim_idle_memory();
                        trimmed = true;
                    }
                }
            }

            if self.should_quit.load(Ordering::Relaxed) {
                while let Some(message) = backend_recv.try_recv() {
                    self.handle_message(message).await;
                }
                self.handle_tick(true);
                break;
            }
        }

        crate::verify_cache::flush_sync();
        self.mod_metadata_manager.write_changes();
        self.discord_rpc.shutdown().await;
        self.send.send(MessageToFrontend::Quit);
    }

    /// Preserve ordering of instance mutations while continuing to observe game exits
    /// and changes to the bandwidth cap during a long-running backend request.
    async fn service_gameplay(&self, receiver: &mut BackendReceiver, work: impl Future<Output = ()>) {
        run_with_gameplay_controls(
            receiver,
            work,
            |control| self.handle_gameplay_control(control),
            || self.check_child_processes(false),
        )
        .await;
    }

    /// Share eligibility with open instance settings without sending environment values or flags.
    pub(crate) fn publish_java_launch_defaults(&self) {
        use aurora::performance;
        let flags = self.config.lock().get().jvm_flags.clone().filter(|config| config.enabled);
        let manual_workers = performance::inherited_worker_options()
            || flags.as_ref().is_some_and(|config| performance::custom_worker_options(&config.flags));
        let manual_heap = performance::InheritedHeap::read().overrides_maximum()
            || flags.as_ref().is_some_and(|config| performance::overrides_heap_maximum(&config.flags));
        let manual_gc = performance::inherited_gc_options()
            || flags.as_ref().is_some_and(|config| performance::custom_gc_options(&config.flags));
        let reduced_count = std::thread::available_parallelism()
            .ok()
            .and_then(|count| aurora::performance::reduced_processor_count(count.get()));
        self.send.send(MessageToFrontend::JavaLaunchDefaults {
            manual_workers,
            manual_heap,
            manual_gc,
            reduced_count,
        });
    }

    pub(crate) fn publish_competitive_preferences(&self, requested: Option<schema::backend_config::CompetitiveConfig>) {
        let saved = self.config.lock().get().competitive;
        self.send.send(MessageToFrontend::CompetitivePreferences { saved, requested });
    }

    pub(crate) fn handle_gameplay_control(&self, control: GameplayControl) {
        match control {
            GameplayControl::Save(config) => {
                if let Err(error) = self.config.lock().try_modify(|settings| settings.competitive = config) {
                    self.send.send_error(format!("Could not save Competitive mode settings: {error}"));
                }
                self.publish_competitive_preferences(Some(config));
                self.sync_gameplay(&mut self.instance_state.write());
            },
            GameplayControl::SessionLimit(edit) => {
                self.apply_gameplay(&mut self.instance_state.write(), Some(edit));
            },
        }
    }

    fn has_active_work(&self) -> bool {
        let instance_state = self.instance_state.read();
        instance_state.instances.iter().any(|instance| {
            !instance.processes.is_empty()
                || !instance.closing_processes.is_empty()
                || instance.launch_keepalive.is_some()
                || instance.frozen_mods_folder
        })
    }

    /// Called under the instance lock so a concurrent spawn and exit cannot publish stale limits.
    pub(crate) fn sync_gameplay(&self, state: &mut BackendStateInstances) {
        self.apply_gameplay(state, None);
    }

    fn apply_gameplay(&self, state: &mut BackendStateInstances, request: Option<DownloadSession>) {
        use bridge::instance::GameActivity;
        let activity = GameActivity::from_statuses(state.instances.iter().map(Instance::status));
        self.quit_coordinator.set_can_quit(activity == GameActivity::Idle);
        let mut config = self.config.lock().get().competitive;
        let mut competitive_active = false;
        for instance in state.instances.iter_mut() {
            let closing = instance.closing_processes.iter_mut().map(|(game, _)| game);
            for game in instance.processes.iter_mut().chain(closing) {
                let selected = config.applies_to(game.multiplayer_quick_play);
                competitive_active |= selected;
                #[cfg(windows)]
                if let Err(error) = game.process.set_game_priority(selected && config.prioritize_game) {
                    log::warn!("Windows could not change Minecraft CPU priority: {error}");
                }
            }
        }
        let session = download_session(state.download_session, config, competitive_active, request);
        if let Some(session) = session {
            config.download_limit = session.current;
        }
        let limits = gameplay_limits(config, competitive_active);
        if self.gameplay.set_limits(limits) || state.download_session != session {
            state.download_session = session;
            self.send.send(MessageToFrontend::GameplayActivity {
                session,
                quiet_launcher: limits.quiet_launcher,
                defer_network: limits.defer_network,
            });
        }
    }

    fn handle_tick(&self, housekeeping: bool) {
        if housekeeping && !self.gameplay.quiet() {
            self.meta.expire();
            self.mod_metadata_manager.write_changes_background();
            crate::verify_cache::flush_if_dirty_background(&self.gameplay);
        }
        self.check_child_processes(housekeeping);
    }

    fn check_child_processes(&self, housekeeping: bool) {
        if !self.has_active_work() {
            return;
        }

        let mut exited = false;
        let mut crashed_instances: Vec<(InstanceID, Arc<str>, Arc<Path>, Option<i32>)> = Vec::new();

        {
            let mut instance_state = self.instance_state.write();
            for instance in instance_state.instances.iter_mut() {
                let mut killed = false;
                let mut unexpected_crash_code: Option<Option<i32>> = None;

                instance.processes.retain_mut(|game| {
                    let process = &mut game.process;
                    match process.try_wait() {
                        Ok(None) => true,
                        Ok(Some(status)) => {
                            log::info!("Child process {} is no longer alive: {}", process.id(), status);
                            killed = true;
                            if !status.success() {
                                unexpected_crash_code = Some(status.code());
                            }
                            false
                        }
                        Err(err) => {
                            log::error!("An error occured while waiting for process {}: {:?}", process.id(), err);
                            killed = true;
                            false
                        },
                    }
                });
                instance.closing_processes.retain_mut(|(game, _)| {
                    let process = &mut game.process;
                    match process.try_wait() {
                        Ok(None) => true,
                        Ok(Some(status)) => {
                            log::info!("Child process {} closed: {}", process.id(), status);
                            killed = true;
                            false
                        }
                        Err(err) => {
                            log::error!("An error occured while waiting for closing process {}: {:?}", process.id(), err);
                            killed = true;
                            false
                        },
                    }
                });

                let now = Instant::now();
                let to_kill = instance.closing_processes.extract_if(.., |(_, deadline)| {
                    now > *deadline
                });
                for (game, _) in to_kill {
                    let process = game.process;
                    log::info!("Force killed process {}", process.id());
                    let result = process.kill();
                    killed = true;
                    if let Err(err) = result {
                        self.send.send_error("Failed to kill instance");
                        log::error!("Failed to kill instance: {err:?}");
                    }
                }

                if killed {
                    exited = true;
                    instance.update_session();
                    self.send.send(instance.create_modify_message());
                } else if let Some(launch_keepalive) = &instance.launch_keepalive && !launch_keepalive.is_alive() {
                    self.send.send(instance.create_modify_message());
                } else if housekeeping && instance.has_active_session() {
                    self.send.send(MessageToFrontend::InstancePlaytimeUpdated {
                        id: instance.id,
                        playtime: instance.playtime(),
                    });
                }

                if let Some(exit_code) = unexpected_crash_code {
                    crashed_instances.push((
                        instance.id,
                        Arc::from(instance.name.as_str()),
                        instance.dot_minecraft_path.clone(),
                        exit_code,
                    ));
                }

                // Idle folders were already checked when registered. Always recover on exit or a frozen folder.
                self.restore_mods_folder_if_stopped_with_check(instance, killed || housekeeping);
            }
            if exited {
                self.sync_gameplay(&mut instance_state);
            }
        }

        for (id, instance_name, dot_minecraft_path, exit_code) in crashed_instances {
            let send = self.send.clone();
            tokio::task::spawn_blocking(move || {
                if let Some(diagnosis) =
                    crate::crash_bisect::diagnose_from_paths(&dot_minecraft_path, None, Some(exit_code))
                {
                    send.send(MessageToFrontend::InstanceCrashed {
                        id,
                        instance_name,
                        exit_code,
                        diagnosis,
                    });
                }
            });
        }

        if (housekeeping || exited) && !self.should_quit.load(Ordering::Relaxed) {
            self.sync_discord_presence();
        }
    }

    pub fn sync_discord_presence(&self) {
        let rpc_config = self.config.lock().get().discord_rpc.clone();
        if !rpc_config.enabled {
            self.discord_rpc.sync(&rpc_config, None);
            return;
        }

        let snapshot = {
            let mut instance_state = self.instance_state.write();
            let mut chosen: Option<crate::discord_rpc::RunningGameSnapshot> = None;
            for instance in instance_state.instances.iter_mut() {
                let running = !instance.processes.is_empty();
                let launching = !running
                    && instance
                        .launch_keepalive
                        .as_ref()
                        .is_some_and(|keepalive| keepalive.is_alive());
                if !running && !launching {
                    continue;
                }
                let started_at_unix_secs = instance
                    .session_started_unix_ms()
                    .and_then(|ms| u64::try_from(ms / 1000).ok());
                let instance_name = instance.name.to_string();
                let config = instance.configuration.get();
                let candidate = crate::discord_rpc::RunningGameSnapshot {
                    instance_name,
                    minecraft_version: config.minecraft_version.to_string(),
                    loader_name: config.loader.pretty_name().to_owned(),
                    started_at_unix_secs,
                    launching,
                };
                if running {
                    chosen = Some(candidate);
                    break;
                }
                chosen.get_or_insert(candidate);
            }
            chosen
        };

        self.discord_rpc.sync(&rpc_config, snapshot.as_ref());
    }

    pub async fn update_http_clients(&self) {
        let proxy_config = self.config.lock().get().proxy.clone();
        let proxy_password: Option<String> = if proxy_config.enabled && proxy_config.auth_enabled {
            match self.secret_storage.get_or_init(PlatformSecretStorage::new).await {
                Ok(storage) => match storage.read_proxy_password().await {
                    Ok(password) => password,
                    Err(e) => {
                        log::warn!("Failed to read proxy password from keyring: {:?}", e);
                        None
                    }
                },
                Err(e) => {
                    log::warn!("Failed to initialize secret storage: {:?}", e);
                    None
                }
            }
        } else {
            None
        };

        self.http_client_provider.update(&*schema::USER_AGENT, &proxy_config, proxy_password.as_deref());
        self.meta.clear();
    }

    /// Signs in from whatever `credentials` hold. `account` names the stored account they were read from: a rotated
    /// refresh credential is saved for it at once, and one Microsoft revoked is deleted, so neither depends on the
    /// later Xbox and Minecraft steps succeeding.
    pub async fn login(
        &self,
        credentials: &mut AccountCredentials,
        account: Option<Uuid>,
        login_tracker: Option<&ProgressTracker>,
        modal_action: Option<&ModalAction>,
    ) -> Result<(MinecraftProfileResponse, MinecraftAccessToken), LoginError> {
        log::info!("Starting login");

        let mut authenticator = Authenticator::new(self.http_client_provider.client());

        if let Some(login_tracker) = login_tracker {
            login_tracker.set_total(AUTH_STAGE_COUNT as usize + 1);
        }

        let mut last_auth_stage = None;
        let mut allow_backwards = true;
        loop {
            if let Some(modal_action) = modal_action && modal_action.has_requested_cancel() {
                return Err(LoginError::CancelledByUser);
            }

            let stage_with_data = credentials.stage();
            let stage = stage_with_data.stage();

            if let Some(login_tracker) = login_tracker {
                login_tracker.set_count(stage as usize + 1);
            }

            if let Some(last_stage) = last_auth_stage {
                if stage > last_stage {
                    allow_backwards = false;
                } else if stage < last_stage && !allow_backwards {
                    log::error!(
                        "Stage {:?} went backwards from {:?} when going backwards isn't allowed. This is most likely a bug with the auth flow!",
                        stage, last_stage
                    );
                    return Err(LoginError::LoginStageErrorBackwards);
                } else if stage == last_stage {
                    log::error!("Stage {:?} didn't change. This is most likely a bug with the auth flow!", stage);
                    return Err(LoginError::LoginStageErrorDidntChange);
                }
            }
            last_auth_stage = Some(stage);

            match stage_with_data {
                auth::credentials::AuthStageWithData::Initial => {
                    log::debug!("Auth Flow: Initial");

                    let Some(modal_action) = modal_action else {
                        return Err(LoginError::NeedsUserInteraction);
                    };

                    let callback_server = serve_redirect::CallbackServer::bind().await?;
                    let pending = authenticator.create_authorization(&callback_server.redirect_uri());
                    modal_action.set_visit_url(ModalActionVisitUrl {
                        message: "Open Microsoft sign-in in browser".into(),
                        url: pending.url.as_str().into(),
                        prevent_auto_finish: false,
                        auto_open: true,
                    });
                    self.send.send(MessageToFrontend::Refresh);

                    log::debug!("Waiting for Microsoft redirect callback");
                    let finished = tokio::select! {
                        finished = callback_server.wait_for_authorization(pending) => finished?,
                        _ = modal_action.request_cancel.cancelled() => {
                            return Err(LoginError::CancelledByUser);
                        }
                    };

                    log::debug!("serve_redirect handled successfully");

                    modal_action.unset_visit_url();
                    self.send.send(MessageToFrontend::Refresh);

                    log::debug!("Finishing authorization, getting msa tokens");
                    let msa_tokens = authenticator.finish_authorization(finished).await?;

                    credentials.msa_access = Some(msa_tokens.access);
                    credentials.msa_refresh = msa_tokens.refresh;
                    credentials.msa_refresh_force_client_id = None;
                },
                auth::credentials::AuthStageWithData::MsaRefresh(refresh) => {
                    log::debug!("Auth Flow: MsaRefresh");

                    match authenticator.refresh_msa(&refresh, &credentials.msa_refresh_force_client_id).await {
                        Ok(Some(msa_tokens)) => {
                            credentials.msa_access = Some(msa_tokens.access);
                            let rotated = msa_tokens.refresh.is_some();
                            if let Some(new_refresh) = msa_tokens.refresh {
                                credentials.msa_refresh = Some(new_refresh);
                            }
                            credentials.msa_refresh_force_client_id = None;
                            if rotated && let Some(account) = account {
                                self.persist_rotated_credentials(account, credentials).await;
                            }
                        },
                        Ok(None) => {
                            if !allow_backwards {
                                return Err(MsaAuthorizationError::InvalidGrant.into());
                            }
                            credentials.msa_refresh = None;
                            credentials.msa_refresh_force_client_id = None;
                        },
                        Err(error) => {
                            // Only an explicit revocation means signing in again; any other failure is reported as is
                            // and the stored credential is kept for the next attempt.
                            if !allow_backwards || !error.is_invalid_grant() {
                                return Err(error.into());
                            }
                            if let Some(account) = account
                                && let Some(secret_storage) = self.get_secret_storage(None).await
                                && let Err(error) = secret_storage.delete_credentials(account).await
                            {
                                log::warn!("Unable to remove a revoked credential: {error}");
                            }
                            credentials.msa_refresh = None;
                            credentials.msa_refresh_force_client_id = None;
                        },
                    }
                },
                auth::credentials::AuthStageWithData::MsaAccess(access) => {
                    log::debug!("Auth Flow: MsaAccess");

                    match authenticator.authenticate_xbox(&access).await {
                        Ok(xbl) => {
                            credentials.xbl = Some(xbl);
                        },
                        Err(error) => {
                            if !allow_backwards || error.is_connection_error() {
                                return Err(error.into());
                            }
                            if !matches!(error, XboxAuthenticateError::NonOkHttpStatus(StatusCode::UNAUTHORIZED)) {
                                log::warn!("Error using msa access to get xbl token: {:?}", error);
                            }
                            credentials.msa_access = None;
                        },
                    }
                },
                auth::credentials::AuthStageWithData::XboxLive(xbl) => {
                    log::debug!("Auth Flow: XboxLive");

                    match authenticator.obtain_xsts(&xbl).await {
                        Ok(xsts) => {
                            credentials.xsts = Some(xsts);
                        },
                        Err(error) => {
                            if !allow_backwards || error.is_connection_error() || error.is_account_condition() {
                                return Err(error.into());
                            }
                            if !matches!(error, XboxAuthenticateError::NonOkHttpStatus(StatusCode::UNAUTHORIZED)) {
                                log::warn!("Error using xbl to get xsts: {:?}", error);
                            }
                            credentials.xbl = None;
                        },
                    }
                },
                auth::credentials::AuthStageWithData::XboxSecure { xsts, userhash } => {
                    log::debug!("Auth Flow: XboxSecure");

                    match authenticator.authenticate_minecraft(&xsts, &userhash).await {
                        Ok(token) => {
                            credentials.access_token = Some(token);
                        },
                        Err(error) => {
                            if !allow_backwards || error.is_connection_error() {
                                return Err(error.into());
                            }
                            if !matches!(error, XboxAuthenticateError::NonOkHttpStatus(StatusCode::UNAUTHORIZED)) {
                                log::warn!("Error using xsts to get minecraft access token: {:?}", error);
                            }
                            credentials.xsts = None;
                        },
                    }
                },
                auth::credentials::AuthStageWithData::AccessToken(access_token) => {
                    log::debug!("Auth Flow: AccessToken");

                    match authenticator.get_minecraft_profile(&access_token).await {
                        Ok(profile) => {
                            if let Some(login_tracker) = login_tracker {
                                login_tracker.set_count(AUTH_STAGE_COUNT as usize + 1);
                            }

                            return Ok((profile, access_token));
                        },
                        Err(error) => {
                            if !allow_backwards || error.is_connection_error() || error.is_account_condition() {
                                return Err(error.into());
                            }
                            if !matches!(error, XboxAuthenticateError::NonOkHttpStatus(StatusCode::UNAUTHORIZED)) {
                                log::warn!("Error using access token to get profile: {:?}", error);
                            }
                            credentials.access_token = None;
                        },
                    }
                },
            }
        }
    }

    pub async fn prelaunch(self: &Arc<Self>, id: InstanceID, modal_action: &ModalAction) {
        self.apply_syncing_to_instance_async(id).await;
        self.prelaunch_setup_mods(id, modal_action).await
    }

    pub async fn apply_syncing_to_instance_async(self: &Arc<Self>, id: InstanceID) {
        let groups = self.config.lock().get().sync_groups.clone();
        let work = crate::syncing::plan_apply_to_instance(
            &groups,
            &self.directories,
            id,
            &mut self.instance_state.write(),
        );
        if let Some(work) = work {
            let directories = Arc::clone(&self.directories);
            let (tx, rx) = tokio::sync::oneshot::channel();
            crate::syncing::enqueue_sync_task(move || {
                crate::syncing::run_apply_to_instance(work, &directories);
                _ = tx.send(());
            });
            let _ = rx.await;
        }
    }

    pub fn spawn_apply_syncing_to_instances(self: &Arc<Self>, ids: Vec<InstanceID>) {
        let groups = self.config.lock().get().sync_groups.clone();
        let works: Vec<_> = {
            let mut instances = self.instance_state.write();
            ids.into_iter()
                .filter_map(|id| crate::syncing::plan_apply_to_instance(&groups, &self.directories, id, &mut instances))
                .collect()
        };
        if works.is_empty() {
            return;
        }
        let directories = Arc::clone(&self.directories);
        crate::syncing::enqueue_sync_task(move || {
            for work in works {
                crate::syncing::run_apply_to_instance(work, &directories);
            }
        });
    }

    pub fn restore_mods_folder_if_stopped(&self, instance: &mut Instance) {
        self.restore_mods_folder_if_stopped_with_check(instance, false);
    }

    pub fn restore_mods_folder_if_stopped_with_check(&self, instance: &mut Instance, force_disk_check: bool) {
        if !instance.processes.is_empty() || !instance.closing_processes.is_empty() {
            return;
        }
        if let Some(keepalive) = &instance.launch_keepalive && keepalive.is_alive() {
            return;
        }

        if !force_disk_check && !instance.frozen_mods_folder {
            return;
        }
        let original_mods_dir = instance.root_path.join("original_mods");
        if !original_mods_dir.exists() {
            instance.frozen_mods_folder = false;
            return;
        }

        let mod_dir = instance.content_state[ContentFolder::Mods].path.clone();

        // Copy sinytra connector cache
        if !instance.configuration.get().sandbox {
            let connector = mod_dir.join(".connector");
            if connector.exists() {
                let original_connector = original_mods_dir.join(".connector");
                _ = std::fs::create_dir_all(&original_connector);
                _ = crate::fs::copy_content_recursive(&connector, &original_connector, false, &|_, _| {});
            }
        }

        _ = std::fs::remove_dir_all(&mod_dir);
        if let Err(err) = std::fs::rename(&original_mods_dir, &mod_dir) {
            self.send.send_error(format!("Unable to restore mods directory: {}", err));
            log::error!("Unable to restore mods directory: {err:?}");
        }

        instance.frozen_mods_folder = false;
    }

    pub async fn prelaunch_setup_mods(self: &Arc<Self>, id: InstanceID, modal_action: &ModalAction) {
        let (loader, minecraft_version, root_dir, dot_minecraft_dir, mods_dir) = if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
            if !instance.processes.is_empty() {
                return;
            }

            let configuration = instance.configuration.get();
            (configuration.loader, configuration.minecraft_version, instance.root_path.clone(), instance.dot_minecraft_path.clone(), instance.content_state[ContentFolder::Mods].path.clone())
        } else {
            return;
        };

        if !mods_dir.is_dir() {
            return;
        }

        let Some(mods) = Instance::load_content(self.clone(), id, ContentFolder::Mods).await else {
            return;
        };

        let mut known_files: FxHashSet<Arc<Path>> = FxHashSet::with_capacity_and_hasher(mods.len() * 2, FxBuildHasher);
        for content in mods.iter() {
            known_files.insert(content.path.clone());
            if let Some(aux) = crate::fs::pandora_aux_path_for_content(&content) {
                known_files.insert(aux.into());
            }
        }

        let mut other_files = Vec::new();
        if let Ok(read_dir) = std::fs::read_dir(&mods_dir) {
            for entry in read_dir {
                let Ok(entry) = entry else {
                    continue;
                };
                let path = entry.path();

                // Remove .pandora.filename mods (todo: get rid of this)
                if let Some(file_name) = path.file_name() {
                    let file_name = file_name.as_encoded_bytes();
                    if file_name.starts_with(b".pandora.") {
                        log::trace!("Removing temporary mod file {:?}", &file_name);
                        _ = std::fs::remove_file(entry.path());
                        continue;
                    }
                }

                if !known_files.contains(&*path) {
                    if let Ok(relative) = path.strip_prefix(&mods_dir) {
                        other_files.push(relative.to_path_buf());
                    }
                }
            }
        }

        let Some(plan) = self.prepare_mods(loader, minecraft_version, &mods, &mods_dir, modal_action).await else {
            return;
        };

        // Queue before moving the original folder. A cancelled launch must never leave a
        // detached copy writing into the user's restored mods directory.
        self.gameplay.run_file_work_in_place(|parallel| {
            if modal_action.has_requested_cancel() || modal_action.get_finished_at().is_some() {
                return;
            }
            let mod_copies = match self.apply_modpack_files(plan, &dot_minecraft_dir, modal_action) {
                Ok(copies) => copies,
                Err(err) => {
                    modal_action.set_finished_with_error(format!("Could not prepare modpack files: {err}").into());
                    return;
                }
            };
            let original_mods_dir = root_dir.join("original_mods");
            {
                let mut state = self.instance_state.write();
                let Some(instance) = state.instances.get_mut(id) else { return };
                if instance.root_path != root_dir || !instance.processes.is_empty() || instance.frozen_mods_folder {
                    return;
                }
                if let Err(err) = std::fs::rename(&mods_dir, &original_mods_dir) {
                    log::error!("Unable to move mods dir ({:?}) to {:?}:\n{:?}", &mods_dir, &original_mods_dir, err);
                    return;
                }
                instance.frozen_mods_folder = true;
            }
            _ = std::fs::create_dir_all(&mods_dir);
            let copy_tracker = modal_action.push_tracker("Copying immutable mods directory".into());
            let copied = Self::apply_copies_to_mods_dir_static(
                &self.directories.content_library_dir,
                &original_mods_dir,
                mod_copies,
                &mods_dir,
                &copy_tracker,
                parallel,
            );
            copy_tracker.set_finished(ProgressTrackerFinishType::from_err(copied.is_err()));
            if let Err(err) = copied {
                modal_action.set_finished_with_error(format!("Could not stage mods: {err}").into());
                return;
            }
            Self::copy_extra_mod_files(&original_mods_dir, &mods_dir, other_files, modal_action);
        }).await;
    }

    fn copy_extra_mod_files(
        original_mods_dir: &Path,
        mods_dir: &Path,
        other_files: Vec<PathBuf>,
        modal_action: &ModalAction,
    ) {
        if !other_files.is_empty() {
            let tracker = modal_action.push_tracker("Copying extra files into mods directory".into());
            tracker.set_total(other_files.len());

            for other_file in other_files {
                let from = original_mods_dir.join(&other_file);
                let to = mods_dir.join(&other_file);

                if from.is_dir() {
                    let name = other_file.file_name().map(|s| s.to_string_lossy()).unwrap_or_default();
                    let inner = modal_action.push_tracker(format!("Copying '{}' folder", name).into());

                    _ = std::fs::create_dir_all(&to);
                    let res = crate::fs::copy_content_recursive(&from, &to, false, &|count, total| {
                        inner.set_count(count as usize);
                        inner.set_total(total as usize);
                    });

                    if let Err(err) = res {
                        log::error!("Unable to copy folder {:?} to {:?}: {}", from, to, err);
                        inner.set_finished(ProgressTrackerFinishType::Error);
                    } else {
                        inner.set_finished(ProgressTrackerFinishType::Normal);
                    }
                } else {
                    let res = crate::fs::fastcopy(&from, &to, true, false);
                    if let Err(err) = res {
                        log::error!("Unable to copy file {:?} to {:?}: {}", from, to, err);
                    }
                }

                tracker.add_count(1);
            }

            tracker.set_finished(ProgressTrackerFinishType::Normal);
        }
    }

    async fn prepare_mods(
        self: &Arc<Self>,
        loader: Loader,
        minecraft_version: Ustr,
        mods: &[InstanceContentSummary],
        mod_dir: &Path,
        modal_action: &ModalAction,
    ) -> Option<ModpackPlan> {
        let mut mod_copies = Vec::new();
        let mut modpack_installs = Vec::new();
        let content_library_dir = self.directories.content_library_dir.clone();

        for summary in &*mods {
            if !summary.enabled {
                continue;
            }

            let refresh = self.download_modpack_children(summary, loader, minecraft_version, modal_action).await;
            if modal_action.has_requested_cancel() || modal_action.get_finished_at().is_some() {
                return None;
            }
            let content_summary = if refresh {
                let metadata = self.mod_metadata_manager.clone();
                let path = summary.path.clone();
                match self.gameplay.run_file_work(move |_| metadata.get_path(&path)).await {
                    Ok(current) if current.hash == summary.content_summary.hash && current.extra.modpack_files().is_some() => current,
                    _ => {
                        modal_action.set_finished_with_error(
                            "The modpack changed during download. Refresh and try again.".into(),
                        );
                        return None;
                    },
                }
            } else {
                summary.content_summary.clone()
            };

            let modpack = match &content_summary.extra {
                ContentType::ModrinthModpack { files, .. } => {
                    Some(files)
                },
                ContentType::CurseforgeModpack { unknown_files, files, .. } => {
                    if !unknown_files.is_empty() {
                        log::warn!("Unable to resolve some curseforge files, mods might be missing from modpack");
                    }
                    Some(files)
                },
                _ => {
                    let path = &summary.path;
                    let Ok(rel_path) = path.strip_prefix(&mod_dir) else {
                        continue;
                    };

                    let extension = path.extension().and_then(OsStr::to_str);
                    let content_library_path = crate::fs::create_content_library_path(&content_library_dir, summary.content_summary.hash, extension);

                    if content_library_path.exists() {
                        mod_copies.push(PrelaunchModCopy {
                            path: rel_path.to_path_buf(),
                            source: PrelaunchModCopySource::FromContentLibrary { hash: summary.content_summary.hash },
                        });
                    } else {
                        mod_copies.push(PrelaunchModCopy {
                            path: rel_path.to_path_buf(),
                            source: PrelaunchModCopySource::FromOriginalMods,
                        });
                    }

                    None
                }
            };

            if let Some(files) = modpack {
                let filtered_files = files.iter().filter(|dl| {
                    let mut id = None;
                    let mut name = None;

                    if let Some(content_summary) = &dl.summary {
                        id = content_summary.id.as_ref().map(|s| &**s);
                        name = content_summary.name.as_ref().map(|s| &**s);
                    }

                    summary.disabled_children.is_enabled(dl.default_disabled, id, name, dl.path.as_str())
                }).cloned().collect::<Vec<_>>();

                modpack_installs.push(ModpackInstall {
                    aux_path: crate::fs::pandora_aux_path_for_content(&summary),
                    files: filtered_files
                });
            }
        }

        Some(ModpackPlan {
            mod_copies,
            modpack_installs,
        })
    }

    fn apply_modpack_files(
        &self,
        plan: ModpackPlan,
        dot_minecraft_dir: &Path,
        modal_action: &ModalAction,
    ) -> std::io::Result<Vec<PrelaunchModCopy>> {
        let ModpackPlan {
            mut mod_copies,
            modpack_installs,
        } = plan;
        for modpack_install in modpack_installs {
            let content_library_dir = &self.directories.content_library_dir.clone();
            let mut aux: Option<AuxiliaryContentMeta> = if let Some(aux_path) = &modpack_install.aux_path {
                Some(crate::fs::read_json(&aux_path).unwrap_or_default())
            } else {
                None
            };

            fn should_override_file(path: &str, dest: &Path, new_sha1: [u8; 20], aux: &Option<AuxiliaryContentMeta>) -> bool {
                let Some(aux) = aux else {
                    return true;
                };
                let Some(old_sha1) = aux.applied_overrides.filename_to_hash.get(path) else {
                    return true;
                };

                // Always try to override config/yosbr/ files
                if path.starts_with("config/yosbr/") {
                    return !crate::fs::check_sha1_hash(dest, new_sha1).unwrap_or(false);
                }

                let mut old_hash = [0u8; 20];
                let Ok(_) = hex::decode_to_slice(&**old_sha1, &mut old_hash) else {
                    return true;
                };

                if let Ok(matches) = crate::fs::check_sha1_hash(dest, old_hash) {
                    // Override the file if the hash on disk matches the old hash, and the override has changed
                    // This makes it so that if the file wasn't modified, it'll override with the new version
                    // But if the file was modified by the user, it'll avoid overriding
                    matches && old_hash != new_sha1
                } else {
                    // File doesn't exist, override it
                    true
                }
            }

            if !modpack_install.files.is_empty() {
                let tracker = modal_action.push_tracker("Copying modpack files".into());
                tracker.set_total(modpack_install.files.len());

                let mut aux_changed = false;

                for file in modpack_install.files {
                    let Some(rel_path) = file.path() else {
                        log::warn!("Skipping mod {:?} because path cannot be determined", file.path);
                        continue;
                    };

                    if let ModpackFileSource::Builtin { bytes } = file.source {
                        if let Some(filename) = rel_path.strip_prefix("mods") {
                            mod_copies.push(PrelaunchModCopy {
                                path: filename.to_path(Path::new(".")),
                                source: PrelaunchModCopySource::FromBytes {
                                    bytes: bytes.clone()
                                }
                            });
                        } else {
                            let dest_path = rel_path.to_path(&dot_minecraft_dir);

                            if should_override_file(file.path.as_str(), &dest_path, file.hash, &aux) {
                                if let Some(aux) = &mut aux {
                                    let sha1 = hex::encode(file.hash);
                                    aux.applied_overrides.filename_to_hash.insert(file.path.as_str().into(), sha1.into());
                                    aux_changed = true;
                                }

                                crate::fs::write_atomic(&dest_path, &bytes)?;
                            }
                        }
                    } else {
                        if let Some(filename) = rel_path.strip_prefix("mods") {
                            mod_copies.push(PrelaunchModCopy {
                                path: filename.to_path(Path::new(".")),
                                source: PrelaunchModCopySource::FromContentLibrary {
                                    hash: file.hash
                                }
                            });
                        } else {
                            let dest_path = rel_path.to_path(&dot_minecraft_dir);

                            let content_path = crate::fs::create_content_library_path(content_library_dir, file.hash, rel_path.extension());

                            if should_override_file(file.path.as_str(), &dest_path, file.hash, &aux) {
                                if let Some(aux) = &mut aux {
                                    let sha1 = hex::encode(file.hash);
                                    aux.applied_overrides.filename_to_hash.insert(file.path.as_str().into(), sha1.into());
                                    aux_changed = true;
                                }

                                std::fs::create_dir_all(dest_path.parent().unwrap())?;
                                crate::fs::fastcopy(&content_path, &dest_path, true, false)?;
                            }
                        }
                    }

                    tracker.add_count(1);
                }

                if let Some(aux_path) = &modpack_install.aux_path && aux_changed {
                    let bytes = serde_json::to_vec(aux.as_ref().unwrap())?;
                    crate::fs::write_safe(&aux_path, &bytes)?;
                }

                tracker.set_finished(ProgressTrackerFinishType::Normal);
            }
        }

        Ok(mod_copies)
    }

    pub(crate) async fn unpack_modpack(
        self: &Arc<Self>,
        loader: Loader,
        minecraft_version: Ustr,
        summary: &InstanceContentSummary,
        game_dir: &Path,
        mods_dir: &Path,
        action: &ModalAction,
    ) {
        let Some(plan) = self
            .prepare_mods(loader, minecraft_version, std::slice::from_ref(summary), mods_dir, action)
            .await
        else {
            return;
        };
        if plan.modpack_installs.len() != 1 {
            action.set_finished_with_error("Select an enabled modpack to unpack.".into());
            return;
        }
        let result = self.gameplay.run_file_work_in_place(|parallel| {
            finish_unpack(action, mods_dir, &summary.path, summary.content_summary.hash, || {
                let copies = self.apply_modpack_files(plan, game_dir, action)?;
                let tracker = action.push_tracker("Copying mod files".into());
                let copied = Self::apply_copies_to_mods_dir_static(
                    &self.directories.content_library_dir,
                    mods_dir,
                    copies,
                    mods_dir,
                    &tracker,
                    parallel,
                );
                tracker.set_finished(ProgressTrackerFinishType::from_err(copied.is_err()));
                copied
            })
        }).await;
        if let Err(err) = result {
            action.set_finished_with_error(format!("Could not unpack the modpack: {err}").into());
        }
    }

    fn apply_copies_to_mods_dir_static(
        content_library_dir: &Path,
        original_mods_dir: &Path,
        mod_copies: Vec<PrelaunchModCopy>,
        mods_dir: &Path,
        tracker: &ProgressTracker,
        parallel: bool,
    ) -> std::io::Result<()> {
        use rayon::prelude::*;

        // Copies run in parallel, so keep only the last copy for each destination. This preserves the
        // sequential behaviour where a later copy (such as a modpack override) replaces an earlier one.
        let mut seen: FxHashSet<PathBuf> = FxHashSet::default();
        let mut mod_copies: Vec<PrelaunchModCopy> =
            mod_copies.into_iter().rev().filter(|mod_copy| seen.insert(mod_copy.path.clone())).collect();
        mod_copies.reverse();

        tracker.set_total(mod_copies.len());

        // Pre-create unique nested subdirectories once before the parallel copy.
        let mut parent_dirs: FxHashSet<PathBuf> = FxHashSet::default();
        for mod_copy in &mod_copies {
            if let Some(parent) = mods_dir.join(&mod_copy.path).parent()
                && parent != mods_dir
            {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
        for parent in parent_dirs {
            std::fs::create_dir_all(parent)?;
        }

        let copy_one = |mod_copy: PrelaunchModCopy| -> std::io::Result<()> {
            let target_path = mods_dir.join(&mod_copy.path);
            match mod_copy.source {
                PrelaunchModCopySource::FromContentLibrary { hash } => {
                    let extension = mod_copy.path.extension();
                    let path = crate::fs::create_content_library_path_osstrext(content_library_dir, hash, extension);

                    if !path.is_file() {
                        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "Missing cached mod file"));
                    }
                    crate::fs::fastcopy(&path, &target_path, true, false)?;
                },
                PrelaunchModCopySource::FromOriginalMods => {
                    // Never hard link: the game writes into the staged folder, and a shared link would
                    // write through into the user's original mod.
                    let src_path = original_mods_dir.join(&mod_copy.path);
                    if src_path != target_path {
                        crate::fs::fastcopy(&src_path, &target_path, true, false)?;
                    }
                },
                PrelaunchModCopySource::FromBytes { bytes } => {
                    std::fs::write(&target_path, &bytes)?;
                },
            }
            tracker.add_count(1);
            Ok(())
        };

        if parallel && mod_copies.len() > 2 {
            crate::ensure_rayon_pool();
            mod_copies.into_par_iter().try_for_each(copy_one)
        } else {
            mod_copies.into_iter().try_for_each(copy_one)
        }
    }

    pub async fn download_modpack_children(self: &Arc<Self>, summary: &InstanceContentSummary, loader: Loader, minecraft_version: Ustr, modal_action: &ModalAction) -> bool {
        let mut curseforge_file_ids = Vec::new();

        let (files, fallback_source) = if let ContentType::ModrinthModpack { files, .. } = &summary.content_summary.extra {
            (files.to_vec(), ContentSource::ModrinthUnknown)
        } else if let ContentType::CurseforgeModpack { unknown_files, files, .. } = &summary.content_summary.extra {
            for unknown_file in unknown_files.iter() {
                curseforge_file_ids.push(unknown_file.file_id);
            }

            (files.to_vec(), ContentSource::Manual)
        } else {
            return false;
        };

        let mut content_install_files = Vec::new();
        let mut manual_downloads = Vec::new();

        for file in files.iter() {
            if let Some(summary) = &file.summary && summary.hash == file.hash {
                continue;
            }

            match &file.source {
                ModpackFileSource::DownloadUrl { url, size } => {
                    content_install_files.push(ContentInstallFile {
                        replace_old: None,
                        path: ContentInstallPath::ModpackFilePath(file.path.clone()),
                        download: ContentDownload::Url {
                            url: url.clone(),
                            sha1: file.hash,
                            size: *size,
                        },
                        content_source: fallback_source.clone(),
                        reason: ContentInstallReason::Modpack,
                    });
                },
                ModpackFileSource::DownloadCurseforge { file_id } => {
                    curseforge_file_ids.push(*file_id);
                },
                ModpackFileSource::Builtin { .. } => {},
            }
        }

        if !curseforge_file_ids.is_empty() {
            let tracker = modal_action.push_tracker("Requesting download URLs from CurseForge".into());
            tracker.set_total(1);

            let files_result = self.meta.fetch(CurseforgeGetFilesMetadataItem(&CurseforgeGetFilesRequest {
                file_ids: curseforge_file_ids,
            })).await;

            tracker.set_count(1);
            tracker.set_finished(ProgressTrackerFinishType::from_err(files_result.is_err()));

            let mut manual_download_files = Vec::new();
            let mut manual_download_tasks = Vec::new();

            if let Ok(files) = files_result {
                for file in files.data.iter() {
                    let sha1 = file.hashes.iter()
                        .find(|hash| hash.algo == 1).map(|hash| &hash.value);
                    let Some(sha1) = sha1 else {
                        continue;
                    };

                    let mut hash = [0u8; 20];
                    let Ok(_) = hex::decode_to_slice(&**sha1, &mut hash) else {
                        log::warn!("File {} has invalid sha1: {}", file.file_name, sha1);
                        continue;
                    };

                    self.mod_metadata_manager.set_cached_curseforge_info(file.id, CachedCurseforgeFileInfo {
                        hash,
                        filename: file.file_name.clone(),
                        disabled_third_party_downloads: file.download_url.is_none()
                    });

                    let Some(filename) = SafePath::new(&file.file_name) else {
                        log::warn!("Skipping file because of invalid filename: {}", file.file_name);
                        continue;
                    };

                    if let Some(download_url) = &file.download_url {
                        content_install_files.push(ContentInstallFile {
                            replace_old: None,
                            path: ContentInstallPath::ModpackFilePath(ModpackFilePath::Filename(filename)),
                            download: ContentDownload::Url {
                                url: download_url.clone(),
                                sha1: hash,
                                size: file.file_length as usize,
                            },
                            content_source: ContentSource::CurseforgeProject { project_id: file.mod_id },
                            reason: ContentInstallReason::Modpack,
                        });
                    } else {
                        manual_download_files.push((file.clone(), hash));
                        manual_download_tasks.push(self.meta.fetch(CurseforgeProjectItem { project_id: file.mod_id }));
                    }
                }
            }

            if !manual_download_tasks.is_empty() {
                let curseforge_projects = futures::future::join_all(manual_download_tasks).await;

                let zipped = curseforge_projects.into_iter().zip(manual_download_files.into_iter());
                for (project, (file, hash)) in zipped {
                    let Ok(project) = project else {
                        continue;
                    };

                    manual_downloads.push(ManualCurseforgeDownload::new(&file, &project, hash));
                }


            }
        }

        if !content_install_files.is_empty() {
            let content_install = ContentInstall {
                target: bridge::install::InstallTarget::Library,
                loader,
                minecraft_version,
                files: content_install_files.into(),
            };

            if !manual_downloads.is_empty() {
                // Unstall content & show manual downloads
                let tracker = modal_action.push_tracker("Waiting for manual downloads".into());
                tracker.add_total(1);
                _ = futures::join! {
                    self.install_content(content_install, modal_action.clone()),
                    async move {
                        self.create_manual_curseforge_download_session(manual_downloads.clone()).await;
                        tracker.add_count(1);
                        tracker.set_finished(ProgressTrackerFinishType::Normal);
                    },
                };
            } else {
                // Install content
                self.install_content(content_install, modal_action.clone()).await;
            }
            true
        } else if !manual_downloads.is_empty() {
            // Show manual downloads
            let tracker = modal_action.push_tracker("Waiting for manual downloads".into());
            tracker.add_total(1);
            self.create_manual_curseforge_download_session(manual_downloads.clone()).await;
            tracker.add_count(1);
            tracker.set_finished(ProgressTrackerFinishType::Normal);

            true
        } else {
            false
        }
    }

    pub fn create_instance_sanitized(&self, name: &str, version: &str, loader: Loader, icon: Option<EmbeddedOrRaw>) -> Option<PathBuf> {
        let mut name = sanitize_filename::sanitize_with_options(name, sanitize_filename::Options { windows: true, ..Default::default() });

        if self.instance_name_used(&name, None) {
            let original_name = name.clone();
            for i in 1..32 {
                let new_name = format!("{original_name} ({i})");
                if !self.instance_name_used(&new_name, None) {
                    name = new_name;
                    break;
                }
            }
        }

        return self.create_instance(&name, version, loader, icon);
    }

    pub fn create_instance(&self, name: &str, version: &str, loader: Loader, icon: Option<EmbeddedOrRaw>) -> Option<PathBuf> {
        log::info!("Creating instance {name}");
        if !crate::fs::is_single_component_path_str(&name) {
            self.send.send_warning(format!("Unable to create instance, name must not be a path: {}", name));
            return None;
        }
        if !sanitize_filename::is_sanitized_with_options(&*name, sanitize_filename::OptionsForCheck { windows: true, ..Default::default() }) {
            self.send.send_warning(format!("Unable to create instance, name is invalid: {}", name));
            return None;
        }
        if self.instance_name_used(name, None) {
            self.send.send_warning("Unable to create instance, name is already used".to_string());
            return None;
        }

        self.file_watching.write().watch_filesystem(self.directories.instances_dir.clone(), WatchTarget::InstancesDir);

        let instance_dir = self.directories.instances_dir.join(name);

        _ = std::fs::create_dir_all(&self.directories.instances_dir);
        // create_dir (not create_dir_all) so an existing folder, including one that
        // differs only by case, is never reused and overwritten
        match std::fs::create_dir(&instance_dir) {
            Ok(()) => {},
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                self.send.send_warning(format!("Unable to create instance, a folder named {name} already exists"));
                return None;
            },
            Err(err) => {
                log::error!("Unable to create instance folder {:?}: {}", instance_dir, err);
                self.send.send_error(format!("Unable to create instance folder: {err}"));
                return None;
            },
        }

        let mut instance_info = InstanceConfiguration::new(version.into(), loader);

        match icon {
            Some(EmbeddedOrRaw::Embedded(e)) => {
                instance_info.instance_fallback_icon = Some(e.into());
            },
            Some(EmbeddedOrRaw::Raw(image_bytes)) => {
                if let Ok(format) = image::guess_format(&*image_bytes) {
                    if format == ImageFormat::Png {
                        let icon_path = instance_dir.join("icon.png");
                        if let Err(err) = crate::fs::write_safe(&icon_path, &*image_bytes) {
                            log::error!("Unable to write instance icon {:?}: {}", icon_path, err);
                            self.send.send_error(format!("Unable to apply icon: {err}"));
                        }
                    } else {
                        self.send.send_error("Unable to apply icon: only pngs are supported");
                    }
                } else {
                    self.send.send_error("Unable to apply icon: unknown format");
                }
            },
            None => {},
        }

        let info_path = instance_dir.join("info_v1.json");
        if let Err(err) = crate::fs::write_safe(&info_path, serde_json::to_string(&instance_info).unwrap().as_bytes()) {
            log::error!("Unable to write instance configuration {:?}: {}", info_path, err);
            self.send.send_error(format!("Unable to create instance: {err}"));
            // The folder was created above by this call, so it holds nothing else
            _ = std::fs::remove_dir_all(&instance_dir);
            return None;
        }

        Some(instance_dir.clone())
    }

    fn instance_name_used(&self, name: &str, except: Option<InstanceID>) -> bool {
        self.instance_state.read().instances.iter()
            .any(|i| Some(i.id) != except && crate::fs::file_names_equal(i.name.as_str(), name))
    }

    pub async fn rename_instance(self: &Arc<Self>, id: InstanceID, name: &str) {
        if !crate::fs::is_single_component_path_str(&name) {
            self.send.send_warning(format!("Unable to rename instance, name must not be a path: {}", name));
            return;
        }
        if !sanitize_filename::is_sanitized_with_options(&*name, sanitize_filename::OptionsForCheck { windows: true, ..Default::default() }) {
            self.send.send_warning(format!("Unable to rename instance, name is invalid: {}", name));
            return;
        }
        // The instance itself is excluded so a case-only rename stays possible
        if self.instance_name_used(name, Some(id)) {
            self.send.send_warning("Unable to rename instance, name is already used".to_string());
            return;
        }

        if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
            if cfg!(windows) {
                self.file_watching.write().unwatch_subdirectories_of_instance(id);
                instance.mark_all_dirty(self, false);
            }

            let new_instance_dir = self.directories.instances_dir.join(name);
            if let Err(err) = std::fs::rename(&instance.root_path, new_instance_dir) {
                self.send.send_error(format!("Unable to rename instance folder: {}", err));
            }
        }

    }

    pub async fn get_login_info(
        &self,
        modal_action: &ModalAction,
        instance_account: Option<Uuid>,
        force_offline: bool,
    ) -> LoginOutcome {
        let (has_any_accounts, selected_account_with_name) = {
            let mut account_info = self.account_info.write();
            let account_info = account_info.get();
            let has_any = !account_info.accounts.is_empty();

            if let Some(uuid) = instance_account.or(account_info.selected_account) {
                if let Some(account) = account_info.accounts.get(&uuid) {
                    if account.offline || force_offline {
                        return LoginOutcome::Authenticated(MinecraftLoginInfo {
                            uuid,
                            username: account.username.clone(),
                            access_token: None,
                        });
                    }
                    (has_any, Some((uuid, account.username.clone())))
                } else {
                    (has_any, None)
                }
            } else {
                (has_any, None)
            }
        };

        let Some((selected_uuid, selected_username)) = selected_account_with_name else {
            return LoginOutcome::NoAccount { has_any_accounts };
        };

        let Some((profile, access_token)) = self.login_flow(modal_action, Some(selected_uuid), false).await else {
            if modal_action.has_requested_cancel() {
                return LoginOutcome::Cancelled;
            }
            return LoginOutcome::OfflineFallbackAvailable { username: selected_username };
        };

        LoginOutcome::Authenticated(MinecraftLoginInfo {
            uuid: profile.id,
            username: profile.name.clone(),
            access_token: Some(access_token),
        })
    }
}

pub enum LoginOutcome {
    Authenticated(MinecraftLoginInfo),
    OfflineFallbackAvailable { username: Arc<str> },
    Cancelled,
    NoAccount { has_any_accounts: bool },
}

impl BackendStateFileWatching {
    pub fn watch_filesystem(&mut self, path: Arc<Path>, target: WatchTarget) {
        let Ok(canonical) = path.canonicalize() else {
            return;
        };

        let canonical: Arc<Path> = if canonical == &*path {
            path.clone()
        } else {
            let is_just_long_path_prefixed = if cfg!(windows) {
                let canonical_bytes = canonical.as_os_str().as_encoded_bytes();
                let path_bytes = path.as_os_str().as_encoded_bytes();
                canonical_bytes.len() == path_bytes.len()+4
                    && &canonical_bytes[..4] == b"\\\\?\\"
                    && &canonical_bytes[4..] == path_bytes
            } else {
                false
            };
            if is_just_long_path_prefixed {
                path.clone()
            } else {
                canonical.into()
            }
        };

        if let Some(old_path) = self.watch_target_to_path.get(&target) && old_path == &path {
            let old_canonical = self.symlink_link_to_src.get(old_path).cloned().unwrap_or(old_path.clone());
            if old_canonical == canonical {
                return;
            }
        }

        if path == canonical {
            log::debug!("Watching {:?} as {:?}", path, target);
        } else {
            log::debug!("Watching {:?} (real path {:?}) as {:?}", path, canonical, target);
        }

        use notify::Watcher;
        if let Err(err) = self.watcher.watch(&path, notify::RecursiveMode::NonRecursive) {
            log::error!("Unable to watch filesystem: {:?}", err);
            return;
        }

        if let Some(old_path) = self.watch_target_to_path.get(&target).cloned() {
            self.remove(&old_path);
            if old_path != path {
                let _ = self.watcher.unwatch(&old_path);
            }
        }

        self.watching.insert(path.clone(), target);
        self.watch_target_to_path.insert(target, path.clone());

        if canonical != path {
            self.symlink_src_to_links.entry(canonical.clone()).or_default().insert(path.clone());
            self.symlink_link_to_src.insert(path, canonical);
        }
    }

    pub fn get_target(&self, path: &Path) -> Option<&WatchTarget> {
        self.watching.get(path)
    }

    pub fn remove(&mut self, path: &Path) -> Option<WatchTarget> {
        if let Some(src) = self.symlink_link_to_src.remove(path) {
            if let Some(links) = self.symlink_src_to_links.get_mut(&src) {
                links.shift_remove(path);
                if links.is_empty() {
                    self.symlink_src_to_links.remove(&src);
                }
            }
        }
        if let Some(target) = self.watching.remove(path) {
            self.watch_target_to_path.remove(&target);
            Some(target)
        } else {
            None
        }
    }

    pub fn unwatch_subdirectories_of_instance(&mut self, id: InstanceID) {
        let targets = [
            WatchTarget::InstanceDotMinecraftDir { id },
            WatchTarget::InstanceWorldDir { id },
            WatchTarget::InstanceSavesDir { id },
        ];
        let content_folder_targets = ContentFolder::iter().map(|folder| {
            WatchTarget::InstanceContentDir { id, folder }
        });
        use notify::Watcher;
        for target in targets.into_iter().chain(content_folder_targets) {
            if let Some(path) = self.watch_target_to_path.remove(&target) {
                self.remove(&path);
                _ = self.watcher.unwatch(&path);
            };
        }
    }

    pub fn all_paths(&self, path: Arc<Path>) -> Vec<Arc<Path>> {
        let mut paths = Vec::new();

        if self.watching.contains_key(&path) {
            paths.push(path.clone());
        } else if let Some(parent) = path.parent() && self.watching.contains_key(parent) {
            paths.push(path.clone());
        }

        if let Some(links) = self.symlink_src_to_links.get(&path) {
            for link in links {
                if self.watching.contains_key(link) {
                    paths.push(link.clone());
                } else if let Some(link_parent) = link.parent() && self.watching.contains_key(link_parent) {
                    paths.push(link.clone());
                }
            }
        }

        if let Some(parent) = path.parent() && let Some(filename) = path.file_name() {
            if let Some(links) = self.symlink_src_to_links.get(parent) {
                for link_parent in links {
                    let child_link: Arc<Path> = link_parent.join(filename).into();
                    if self.watching.contains_key(&child_link) {
                        paths.push(child_link.clone());
                    } else if self.watching.contains_key(link_parent) {
                        paths.push(child_link.clone());
                    }
                }
            }
        }

        paths
    }
}

#[derive(thiserror::Error, Debug)]
pub enum LoginError {
    #[error("Login stage error: Backwards")]
    LoginStageErrorBackwards,
    #[error("Login stage error: Didn't change")]
    LoginStageErrorDidntChange,
    #[error("{0}")]
    ProcessAuthorizationError(#[from] ProcessAuthorizationError),
    #[error("{0}")]
    MsaAuthorizationError(#[from] MsaAuthorizationError),
    #[error("{0}")]
    XboxAuthenticateError(#[from] XboxAuthenticateError),
    #[error("Needs user interaction")]
    NeedsUserInteraction,
    #[error("Cancelled by user")]
    CancelledByUser,
}

impl LoginError {
    /// Only delete persisted credentials when Microsoft explicitly rejects/revokes the grant.
    /// Transient network errors, timeouts, and Xbox/Mojang outages must never wipe a valid refresh token.
    pub fn should_clear_stored_credentials(&self) -> bool {
        matches!(self, Self::MsaAuthorizationError(err) if err.is_invalid_grant())
    }
}

/// The download queue can outlive the file the player selected. Check the source again
/// before unpacking and before removing it, and keep it if copying failed or was cancelled.
fn finish_unpack(
    action: &ModalAction,
    mods: &Path,
    archive: &Path,
    expected: [u8; 20],
    unpack: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let stopped = || action.has_requested_cancel() || action.get_finished_at().is_some();
    if stopped() {
        return Ok(());
    }
    let check_source = || -> std::io::Result<()> {
        if archive.parent() != Some(mods)
            || !archive.symlink_metadata()?.is_file()
            || archive.canonicalize()?.parent() != Some(mods.canonicalize()?.as_path())
            || !crate::fs::check_sha1_hash(archive, expected)?
        {
            return Err(std::io::Error::other("The selected modpack changed. Refresh and try again."));
        }
        Ok(())
    };
    check_source()?;
    if stopped() {
        return Ok(());
    }
    unpack()?;
    if stopped() {
        return Ok(());
    }
    check_source()?;
    if !stopped() {
        std::fs::remove_file(archive)?;
    }
    Ok(())
}

struct ModpackInstall {
    aux_path: Option<PathBuf>,
    files: Vec<ModpackFile>,
}

struct ModpackPlan {
    mod_copies: Vec<PrelaunchModCopy>,
    modpack_installs: Vec<ModpackInstall>,
}

struct PrelaunchModCopy {
    path: PathBuf,
    source: PrelaunchModCopySource
}

enum PrelaunchModCopySource {
    FromContentLibrary {
        hash: [u8; 20]
    },
    FromOriginalMods,
    FromBytes {
        bytes: Arc<[u8]>,
    }
}

/// Event-driven 250ms filesystem event debouncer running on Tokio instead of a dedicated
/// 4 Hz polling OS thread. Stitches paired `RenameMode::From` + `RenameMode::To` events into
/// `RenameMode::Both` so renames keep their identity across OS watchers.
async fn debounce_fs_events(
    mut raw_rx: Receiver<notify::Result<notify::Event>>,
    out_tx: tokio::sync::mpsc::Sender<Result<Vec<notify::Event>, Vec<notify::Error>>>,
) {
    use notify::{EventKind, event::{ModifyKind, RenameMode}};

    const DEBOUNCE_WINDOW: Duration = Duration::from_millis(250);

    while let Some(first) = raw_rx.recv().await {
        let mut events = Vec::new();
        let mut errors = Vec::new();
        match first {
            Ok(ev) => events.push(ev),
            Err(err) => errors.push(err),
        }

        let deadline = tokio::time::Instant::now() + DEBOUNCE_WINDOW;
        loop {
            match tokio::time::timeout_at(deadline, raw_rx.recv()).await {
                Ok(Some(Ok(ev))) => events.push(ev),
                Ok(Some(Err(err))) => errors.push(err),
                Ok(None) | Err(_) => break,
            }
        }

        if !errors.is_empty() && out_tx.send(Err(errors)).await.is_err() {
            break;
        }

        // Stitch adjacent RenameMode::From + RenameMode::To pairs into RenameMode::Both.
        let mut stitched = Vec::with_capacity(events.len());
        let mut iter = events.into_iter().peekable();
        while let Some(ev) = iter.next() {
            if matches!(ev.kind, EventKind::Modify(ModifyKind::Name(RenameMode::From)))
                && ev.paths.len() == 1
                && let Some(next) = iter.peek()
                && matches!(next.kind, EventKind::Modify(ModifyKind::Name(RenameMode::To)))
                && next.paths.len() == 1
                && ev.attrs.tracker() == next.attrs.tracker()
            {
                let next = iter.next().unwrap();
                let mut combined = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)));
                combined.paths.push(ev.paths.into_iter().next().unwrap());
                combined.paths.push(next.paths.into_iter().next().unwrap());
                stitched.push(combined);
            } else {
                stitched.push(ev);
            }
        }

        if !stitched.is_empty() && out_tx.send(Ok(stitched)).await.is_err() {
            break;
        }
    }
}

/// Compacts process heaps and hints the OS to release cold startup/idle pages from the working set.
fn trim_idle_memory() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Memory::{
            GetProcessHeap, GetProcessHeaps, HEAP_FLAGS, HeapCompact, SETPROCESSWORKINGSETSIZEEX_FLAGS,
            SetProcessWorkingSetSizeEx,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;

        let mut heaps = [HANDLE::default(); 32];
        let count = GetProcessHeaps(&mut heaps) as usize;
        if count > 0 {
            for &heap in heaps.iter().take(count.min(heaps.len())) {
                if !heap.is_invalid() {
                    let _ = HeapCompact(heap, HEAP_FLAGS(0));
                }
            }
        } else if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, HEAP_FLAGS(0));
        }
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}
