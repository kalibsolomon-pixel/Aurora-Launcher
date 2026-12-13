use std::{collections::HashMap, io::Cursor, path::Path, sync::Arc, time::SystemTime};

use bridge::{message::{AccountSkinResult, BridgeDataLoadState, MessageToFrontend, SkinLibrary}};
use image::{DynamicImage, RgbaImage};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use schema::{minecraft_profile::SkinVariant, unique_bytes::UniqueBytes};
use sha1::{Digest, Sha1};
use tokio::sync::oneshot::Sender;
use uuid::Uuid;

use crate::{BackendState, fs::FolderChanges};

pub struct SkinManager {
    skin_cache: FxHashMap<[u8; 20], UniqueBytes>,
    skins_download: FxHashMap<Arc<str>, SkinEntry>,
    pub skin_library_state: BridgeDataLoadState,
    skin_library_last: Vec<(SystemTime, Arc<Path>, UniqueBytes)>,
    skin_library: Arc<[UniqueBytes]>,
    skin_library_changes: FolderChanges,
    skin_path_map: HashMap<UniqueBytes, Arc<Path>>
}

impl Default for SkinManager {
    fn default() -> Self {
        Self {
            skin_cache: FxHashMap::default(),
            skins_download: Default::default(),
            skin_library_state: Default::default(),
            skin_library_last: Default::default(),
            skin_library: Default::default(),
            skin_library_changes: FolderChanges::all_dirty(),
            skin_path_map: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod avatar_tests {
    use super::*;
    use aurora::gameplay::{Gameplay, Limits};
    use tokio::{
        sync::oneshot,
        time::{Duration, timeout},
    };

    #[test]
    fn observed_changes_during_a_scan_reload_after_releasing_the_library_lock() {
        let library = RwLock::new(SkinManager::default());
        let state = library.read().skin_library_state.clone();
        state.load_started();
        state.set_observed();
        state.set_dirty();
        assert!(!state.should_load());
        let mut reloaded = false;
        SkinManager::finish_library_load(library.write(), || {
            let manager = library.try_write().expect("reload must be able to claim the library");
            assert!(manager.skin_library_state.should_load());
            manager.skin_library_state.load_started();
            reloaded = true;
        });
        assert!(reloaded);
        SkinManager::finish_library_load(library.write(), || panic!("no changes during the second scan"));
    }

    #[tokio::test]
    async fn in_flight_avatar_pauses_until_preview_or_game_exit() {
        for open_preview in [true, false] {
            let gameplay = Gameplay::default();
            let manager = RwLock::new(SkinManager::default());
            manager.write().skins_download.insert(
                "current".into(),
                SkinEntry::Loading {
                    accounts: vec![Uuid::nil()],
                    frontend_requests: Vec::new(),
                    preview: None,
                },
            );
            let attempts = std::cell::Cell::new(0);
            let mut waiting = std::pin::pin!(SkinManager::fetch_avatar(&manager, &gameplay, "current", || async {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    std::future::pending::<()>().await;
                }
                attempts.get()
            }));
            assert!(futures::poll!(&mut waiting).is_pending());
            assert_eq!(attempts.get(), 1);
            gameplay.set_limits(Limits {
                defer_network: true,
                ..Default::default()
            });
            assert!(timeout(Duration::from_millis(10), &mut waiting).await.is_err());
            assert_eq!(attempts.get(), 1);
            let (send, _request) = oneshot::channel();
            if open_preview {
                let mut guard = manager.write();
                let Some(SkinEntry::Loading {
                    frontend_requests,
                    preview,
                    ..
                }) = guard.skins_download.get_mut("current")
                else {
                    panic!("interrupted avatar must still be pending");
                };
                frontend_requests.push((SkinVariant::Classic, send));
                preview.take().unwrap().send(()).unwrap();
            } else {
                gameplay.set_limits(Default::default());
            }
            assert_eq!(timeout(Duration::from_secs(1), waiting).await.unwrap(), Some(2));
            assert_eq!(gameplay.network_deferred(), open_preview);
        }
    }

    #[test]
    fn dropped_preview_and_superseded_avatar_are_not_fetched() {
        let mut manager = SkinManager::default();
        let (send, request) = oneshot::channel();
        manager.skins_download.insert(
            "old".into(),
            SkinEntry::Loading {
                accounts: Vec::new(),
                frontend_requests: vec![(SkinVariant::Classic, send)],
                preview: None,
            },
        );
        assert!(matches!(manager.avatar_action("old", true), Some(AvatarAction::Preview)));
        drop(request);
        assert!(manager.avatar_action("old", false).is_none());
        assert!(!manager.skins_download.contains_key("old"));
    }
}

enum AvatarAction {
    Wait(tokio::sync::oneshot::Receiver<()>),
    Background,
    Preview,
}

enum SkinEntry {
    Loading {
        accounts: Vec<Uuid>,
        frontend_requests: Vec<(SkinVariant, Sender<AccountSkinResult>)>,
        preview: Option<Sender<()>>,
    },
    Loaded {
        skin: UniqueBytes,
        head: UniqueBytes,
    },
    Failed,
}

impl SkinManager {
    fn create_skin(&mut self, image: RgbaImage, bytes: &[u8]) -> UniqueBytes {
        let key: [u8; 20] = Sha1::digest(image.as_raw()).into();
        if let Some(cached) = self.skin_cache.get(&key) {
            cached.clone()
        } else {
            if self.skin_cache.len() >= 512 {
                self.skin_cache.clear();
            }
            let skin = UniqueBytes::new(bytes);
            self.skin_cache.insert(key, skin.clone());
            skin
        }
    }

    pub fn remove_skin(backend: &BackendState, image_bytes: UniqueBytes) {
        let skin_manager = backend.skin_manager.write();
        let Some(skin_path) = skin_manager.skin_path_map.get(&image_bytes) else {
            log::warn!("Unable to find skin for deletion");
            return;
        };
        let Ok(_) = std::fs::remove_file(skin_path) else {
            log::warn!("Unable to delete skin at {}", skin_path.display());
            return;
        };
    }

    pub fn frontend_request(
        backend: &BackendState,
        skin_url: Arc<str>,
        skin_variant: SkinVariant,
        send: Sender<AccountSkinResult>
    ) {
        {
            let mut skin_manager = backend.skin_manager.write();
            if let Some(existing) = skin_manager.skins_download.get_mut(&skin_url) {
                match existing {
                    SkinEntry::Loading {
                        frontend_requests,
                        preview,
                        ..
                    } => {
                        frontend_requests.push((skin_variant, send));
                        // Opening the Skins page promotes a deferred avatar to an explicit request.
                        if let Some(wake) = preview.take() {
                            let _ = wake.send(());
                        }
                    },
                    SkinEntry::Loaded { skin, .. } => {
                        let skin = skin.clone();
                        drop(skin_manager);
                        _ = send.send(AccountSkinResult::Success {
                            skin: Some(skin),
                            variant: skin_variant,
                        });
                    },
                    SkinEntry::Failed => {}
                }
                return;
            }
            skin_manager.skins_download.insert(skin_url.clone(), SkinEntry::Loading {
                accounts: Vec::new(),
                frontend_requests: vec![(skin_variant, send)],
                preview: None,
            });
        }

        Self::download_skin(backend, skin_url);
    }

    pub fn update_account(backend: &BackendState, account: Uuid, skin_url: Arc<str>) {
        {
            let mut skin_manager = backend.skin_manager.write();
            // Only the latest account image should be applied if it changes during a match.
            for entry in skin_manager.skins_download.values_mut() {
                if let SkinEntry::Loading { accounts, .. } = entry {
                    accounts.retain(|id| *id != account);
                }
            }
            if let Some(existing) = skin_manager.skins_download.get_mut(&skin_url) {
                match existing {
                    SkinEntry::Loading { accounts, .. } => {
                        accounts.push(account);
                    },
                    SkinEntry::Loaded { head, .. } => {
                        let head = head.clone();
                        drop(skin_manager);
                        backend.account_info.write().modify(move |account_info| {
                            if let Some(account) = account_info.accounts.get_mut(&account) {
                                account.head = Some(head);
                            }
                        });
                    },
                    SkinEntry::Failed => {}
                }
                return;
            }
            skin_manager.skins_download.insert(
                skin_url.clone(),
                SkinEntry::Loading {
                    accounts: vec![account],
                    frontend_requests: Vec::new(),
                    preview: None,
                },
            );
        }

        Self::download_skin(backend, skin_url);
    }

    pub fn is_valid_size(image: &DynamicImage) -> bool {
        if image.width() != 64 {
            return false;
        }
        image.height() == 64 || image.height() == 32
    }

    fn set_failed(skin_manager: Arc<RwLock<Self>>, skin_url: Arc<str>) {
        let previous = skin_manager.write().skins_download.insert(skin_url, SkinEntry::Failed);

        if let Some(SkinEntry::Loading { frontend_requests, .. }) = previous {
            for (_, frontend_request) in frontend_requests {
                _ = frontend_request.send(AccountSkinResult::UnableToLoadSkin);
            }
        }
    }

    fn download_skin(backend: &BackendState, skin_url: Arc<str>) {
        let skin_manager = backend.skin_manager.clone();
        let account_info = backend.account_info.clone();
        let clients = backend.http_client_provider.clone();
        let gameplay = backend.gameplay.clone();

        tokio::task::spawn(async move {
            let request = || async { clients.client().get(&*skin_url).send().await?.error_for_status()?.bytes().await };
            let Some(result) = Self::fetch_avatar(&skin_manager, &gameplay, &skin_url, request).await else {
                return;
            };
            let Ok(bytes) = result else {
                log::warn!("Http error while downloading skin bytes from {}", skin_url);
                Self::set_failed(skin_manager, skin_url);
                return;
            };
            let Ok(mut image) = image::load_from_memory(&bytes) else {
                log::warn!("Image load error for skin from {}", skin_url);
                Self::set_failed(skin_manager, skin_url);
                return;
            };
            if !Self::is_valid_size(&image) {
                log::warn!("Invalid skin size for {}, got {}x{}", skin_url, image.width(), image.height());
                Self::set_failed(skin_manager, skin_url);
                return;
            }

            log::info!("Successfully downloaded skin from {}", skin_url);

            let mut head = image.crop(8, 8, 8, 8);
            let head_overlay = image.crop(40, 8, 8, 8);

            image::imageops::overlay(&mut head, &head_overlay, 0, 0);

            let mut head_bytes = Vec::new();
            let mut cursor = Cursor::new(&mut head_bytes);
            let encoder = image::codecs::png::PngEncoder::new_with_quality(
                &mut cursor,
                image::codecs::png::CompressionType::Best,
                Default::default()
            );
            if head.write_with_encoder(encoder).is_err() {
                log::warn!("Error creating head for {}", skin_url);
                Self::set_failed(skin_manager, skin_url);
                return;
            }

            let mut skin_manager_guard = skin_manager.write();
            let head_png = UniqueBytes::new(&head_bytes);
            let skin = skin_manager_guard.create_skin(image.into_rgba8(), &*bytes);

            let previous = skin_manager_guard.skins_download.insert(skin_url.clone(), SkinEntry::Loaded {
                skin: skin.clone(),
                head: head_png.clone()
            });

            drop(skin_manager_guard);

            let Some(SkinEntry::Loading {
                accounts,
                frontend_requests,
                ..
            }) = previous
            else {
                return;
            };

            for (variant, frontend_request) in frontend_requests {
                _ = frontend_request.send(AccountSkinResult::Success {
                    skin: Some(skin.clone()),
                    variant,
                });
            }

            if accounts.is_empty() {
                return;
            }

            let mut account_info = account_info.write();
            account_info.modify(move |info| {
                for uuid in accounts {
                    if let Some(account) = info.accounts.get_mut(&uuid) {
                        account.head = Some(head_png.clone());
                    }
                }
            });
        });
    }

    async fn fetch_avatar<T, F: Future<Output = T>>(
        manager: &RwLock<Self>,
        gameplay: &aurora::gameplay::Gameplay,
        url: &str,
        request: impl Fn() -> F,
    ) -> Option<T> {
        loop {
            // Recheck the account and any preview requests after each pause or wake.
            let action = manager.write().avatar_action(url, gameplay.network_deferred())?;
            match action {
                AvatarAction::Wait(wake) => tokio::select! {
                    _ = gameplay.wait_for_background() => {},
                    _ = wake => {},
                },
                AvatarAction::Preview => return Some(request().await),
                AvatarAction::Background => {
                    if let Some(result) = gameplay.until_network_paused(request()).await {
                        return Some(result);
                    }
                },
            }
        }
    }

    fn avatar_action(&mut self, url: &str, deferred: bool) -> Option<AvatarAction> {
        let Some(SkinEntry::Loading {
            accounts,
            frontend_requests,
            preview,
        }) = self.skins_download.get_mut(url)
        else {
            return None;
        };
        *preview = None;
        frontend_requests.retain(|(_, send)| !send.is_closed());
        if !frontend_requests.is_empty() {
            return Some(AvatarAction::Preview);
        }
        if accounts.is_empty() {
            self.skins_download.remove(url);
            return None;
        }
        if deferred {
            let (wake, wait) = tokio::sync::oneshot::channel();
            *preview = Some(wake);
            return Some(AvatarAction::Wait(wait));
        }
        Some(AvatarAction::Background)
    }

    pub fn skin_library_mark_dirty(backend: &Arc<BackendState>, changes: FolderChanges) {
        if changes.is_empty() {
            return;
        }

        let mut skin_manager = backend.skin_manager.write();
        changes.apply_to(&mut skin_manager.skin_library_changes);

        skin_manager.skin_library_state.set_dirty();
        if skin_manager.skin_library_state.should_load() {
            drop(skin_manager);
            Self::load_skin_library(backend);
        }
    }

    /// Reloads the library after the user adds a skin. The file watcher's reload waits until the Skins page redraws,
    /// which may not happen on its own after a slow add such as copying a player's skin.
    pub fn skin_added(backend: &Arc<BackendState>) {
        backend.skin_manager.read().skin_library_state.set_observed();
        Self::skin_library_mark_dirty(backend, FolderChanges::all_dirty());
    }

    pub fn load_skin_library(backend: &Arc<BackendState>) {
        let (all_dirty, dirty_paths) = {
            let mut skin_manager = backend.skin_manager.write();
            if skin_manager.skin_library_changes.is_empty() {
                return;
            }

            if !skin_manager.skin_library_state.should_load() {
                return;
            }
            skin_manager.skin_library_state.load_started();

            skin_manager.skin_library_changes.take()
        };

        let gameplay = backend.gameplay.clone();
        let backend = backend.clone();
        backend.file_watching.write().watch_filesystem(backend.directories.skin_library_dir.clone(), crate::WatchTarget::SkinLibraryDir);

        if all_dirty {
            gameplay.spawn_file_work(move || {
                let Ok(read_dir) = std::fs::read_dir(&backend.directories.skin_library_dir) else {
                    let mut skin_manager = backend.skin_manager.write();
                    skin_manager.skin_library_last = Default::default();
                    skin_manager.skin_library = Default::default();
                    skin_manager.skin_path_map = Default::default();
                    backend.send.send(MessageToFrontend::SkinLibraryUpdated {
                        skin_library: SkinLibrary {
                            state: skin_manager.skin_library_state.clone(),
                            skins: skin_manager.skin_library.clone(),
                            folder: backend.directories.skin_library_dir.clone(),
                        }
                    });
                    Self::finish_library_load(skin_manager, || Self::load_skin_library(&backend));
                    return;
                };

                let mut skins = Vec::new();
                for entry in read_dir {
                    let Ok(entry) = entry else {
                        break;
                    };

                    let path = entry.path();

                    let Ok(bytes) = std::fs::read(&path) else {
                        continue;
                    };
                    let Ok(image) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) else {
                        continue;
                    };
                    if !Self::is_valid_size(&image) {
                        continue;
                    }

                    let mut time = SystemTime::UNIX_EPOCH;
                    if let Ok(metadata) = path.metadata() {
                        if let Ok(created) = metadata.created() {
                            time = time.max(created);
                        }
                        if let Ok(modified) = metadata.modified() {
                            time = time.max(modified);
                        }
                    }

                    let path: Arc<Path> = path.into();


                    skins.push((time, path, image, bytes));
                }

                skins.sort_by_key(|(time, _, _, _)| *time);

                let mut skin_manager = backend.skin_manager.write();
                let skins = skins.into_iter().map(|(time, path, image, bytes)| {
                    (time, path, skin_manager.create_skin(image.to_rgba8(), &bytes))
                }).collect::<Vec<_>>();
                skin_manager.skin_library = skins.iter().map(|(_, _, bytes)| bytes.clone()).collect();
                skin_manager.skin_path_map = skins.iter().map(|(_, path, bytes)| (bytes.clone(), path.clone())).collect();
                skin_manager.skin_library_last = skins;
                backend.send.send(MessageToFrontend::SkinLibraryUpdated {
                    skin_library: SkinLibrary {
                        state: skin_manager.skin_library_state.clone(),
                        skins: skin_manager.skin_library.clone(),
                        folder: backend.directories.skin_library_dir.clone(),
                    }
                });
                Self::finish_library_load(skin_manager, || Self::load_skin_library(&backend));
            });
        } else {
            gameplay.spawn_file_work(move || {
                let mut skins = Vec::new();
                for path in &dirty_paths {
                    let mut time = SystemTime::UNIX_EPOCH;
                    if let Ok(metadata) = path.metadata() {
                        if let Ok(created) = metadata.created() {
                            time = time.max(created);
                        }
                        if let Ok(modified) = metadata.modified() {
                            time = time.max(modified);
                        }
                    }

                    let Ok(bytes) = std::fs::read(&path) else {
                        continue;
                    };
                    let Ok(image) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) else {
                        continue;
                    };
                    if !Self::is_valid_size(&image) {
                        continue;
                    }

                    skins.push((time, path.clone(), image, bytes));
                }

                let mut skin_manager = backend.skin_manager.write();

                let mut skins = skins.into_iter().map(|(time, path, image, bytes)| {
                    (time, path, skin_manager.create_skin(image.to_rgba8(), &bytes))
                }).collect::<Vec<_>>();

                for existing in std::mem::take(&mut skin_manager.skin_library_last) {
                    if !dirty_paths.contains(&existing.1) {
                        skins.push(existing);
                    }
                }

                skins.sort_by_key(|(time, _, _)| *time);

                skin_manager.skin_library = skins.iter().map(|(_, _, bytes)| bytes.clone()).collect();
                skin_manager.skin_path_map = skins.iter().map(|(_, path, bytes)| (bytes.clone(), path.clone())).collect();
                skin_manager.skin_library_last = skins;
                backend.send.send(MessageToFrontend::SkinLibraryUpdated {
                    skin_library: SkinLibrary {
                        state: skin_manager.skin_library_state.clone(),
                        skins: skin_manager.skin_library.clone(),
                        folder: backend.directories.skin_library_dir.clone(),
                    }
                });
                Self::finish_library_load(skin_manager, || Self::load_skin_library(&backend));
            });
        }
    }

    fn finish_library_load(manager: parking_lot::RwLockWriteGuard<'_, Self>, reload: impl FnOnce()) {
        manager.skin_library_state.load_finished();
        let dirty = manager.skin_library_state.should_load();
        // An observed file change can have arrived while this scan was queued. The next
        // scan takes the same write lock to claim the accumulated changes.
        drop(manager);
        if dirty {
            reload();
        }
    }
}
