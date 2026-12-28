use std::{borrow::Cow, io::{BufRead, Read}, sync::{Arc, atomic::Ordering}, time::{Duration, Instant, SystemTime}};

use auth::{credentials::AccountCredentials, models::MinecraftAccessToken, secret::PlatformSecretStorage};
use bridge::{
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget}, instance::{ContentFolder, ContentSummary, ContentType, InstanceID}, keep_alive::KeepAlive, message::{AccountCapesResult, AccountSkinResult, EmbeddedOrRaw, GameOutputMsg, LogFiles, MessageToBackend, MessageToFrontend, QuickPlayLaunch}, meta::MetadataResult, modal_action::{ModalAction, ModalActionVisitUrl, ProgressTrackerFinishType}, serial::AtomicOptionSerial
};
use futures::TryFutureExt;
use schema::{auxiliary::AuxiliaryContentMeta, content::{ContentInstallReason, ContentSource}, curseforge::CurseforgeGetModFilesRequest, loader::Loader, minecraft_profile::{MinecraftProfileResponse, SkinVariant}, modrinth::ModrinthLoader, quickplay::QuickplayPreset, version::{LaunchArgument, LaunchArgumentValue}};
use serde::{Deserialize, Serialize};
use strum::IntoEnumIterator;
use tokio::{io::AsyncBufReadExt, sync::{Semaphore, TryAcquireError}};
use ustr::Ustr;
use uuid::Uuid;

use crate::{
    BackendState, CachedMinecraftProfile, LoginError, account::BackendAccount, arcfactory::ArcStrFactory, fs::FolderChanges, instance::Instance, launch::{ArgumentExpansionKey, LaunchError}, log_reader, metadata::{items::{AssetsIndexMetadataItem, CurseforgeChangelogMetadataItem, CurseforgeGetModFilesMetadataItem, CurseforgeSearchMetadataItem, FabricLoaderManifestMetadataItem, ForgeInstallerMavenMetadataItem, MinecraftVersionManifestMetadataItem, MinecraftVersionMetadataItem, ModrinthChangelogMetadataItem, ModrinthProjectMetadataItem, ModrinthProjectVersionsMetadataItem, ModrinthSearchMetadataItem, ModrinthV3VersionUpdateMetadataItem, ModrinthVersionUpdateMetadataItem, MojangJavaRuntimeComponentMetadataItem, MojangJavaRuntimesMetadataItem, NeoforgeInstallerMavenMetadataItem, VersionUpdateParameters, VersionV3LoaderFields, VersionV3UpdateParameters}, manager::MetaLoadError}, mod_metadata::{ContentUpdateAction, ContentUpdateKey}, skin_manager::SkinManager
};

/// A dismissed review must not start downloading a JAR when competitive play ends.
/// This only drives read-only previews. Install and update transactions finish independently.
async fn send_preview<T>(mut channel: tokio::sync::oneshot::Sender<T>, preview: impl Future<Output = T>) {
    tokio::select! {
        biased;
        _ = channel.closed() => {},
        result = preview => { _ = channel.send(result); },
    }
}

impl BackendState {
    pub async fn handle_message(self: &Arc<Self>, message: MessageToBackend) {
        if matches!(&message,
            MessageToBackend::StartInstanceByName { .. } | MessageToBackend::StartInstance { .. }
            | MessageToBackend::CreateInstance { .. } | MessageToBackend::DuplicateInstance { .. }
            | MessageToBackend::ExportInstance { .. } | MessageToBackend::InstallContent { .. }
            | MessageToBackend::CreateInstanceFromFile { .. } | MessageToBackend::ImportFromOtherLauncher { .. }
            | MessageToBackend::Login { .. } | MessageToBackend::AddNewAccount { .. } | MessageToBackend::UnzipModpack { .. }
        ) {
            bridge::quit::mark_activity();
        }
        match message {
            MessageToBackend::RequestMetadata { request, force_reload } => {
                let meta = self.meta.clone();
                let send = self.send.clone();
                tokio::task::spawn(async move {
                    let (result, keep_alive_handle) = match request {
                        bridge::meta::MetadataRequest::MinecraftVersionManifest => {
                            let (result, handle) = meta.fetch_with_keepalive(MinecraftVersionManifestMetadataItem, force_reload).await;
                            (result.map(MetadataResult::MinecraftVersionManifest), handle)
                        },
                        bridge::meta::MetadataRequest::FabricLoaderManifest => {
                            let (result, handle) = meta.fetch_with_keepalive(FabricLoaderManifestMetadataItem, force_reload).await;
                            (result.map(MetadataResult::FabricLoaderManifest), handle)
                        },
                        bridge::meta::MetadataRequest::ForgeMavenManifest => {
                            let (result, handle) = meta.fetch_with_keepalive(ForgeInstallerMavenMetadataItem, force_reload).await;
                            (result.map(MetadataResult::ForgeMavenManifest), handle)
                        },
                        bridge::meta::MetadataRequest::NeoforgeMavenManifest => {
                            let (result, handle) = meta.fetch_with_keepalive(NeoforgeInstallerMavenMetadataItem, force_reload).await;
                            (result.map(MetadataResult::NeoforgeMavenManifest), handle)
                        },
                        bridge::meta::MetadataRequest::ModrinthSearch(ref search) => {
                            let (result, handle) = meta.fetch_with_keepalive(ModrinthSearchMetadataItem(search), force_reload).await;
                            (result.map(MetadataResult::ModrinthSearchResult), handle)
                        },
                        bridge::meta::MetadataRequest::ModrinthProjectVersions(ref project_versions) => {
                            let (result, handle) = meta.fetch_with_keepalive(ModrinthProjectVersionsMetadataItem(project_versions.clone()), force_reload).await;
                            (result.map(MetadataResult::ModrinthProjectVersionsResult), handle)
                        },
                        bridge::meta::MetadataRequest::ModrinthProject(ref project) => {
                            let (result, handle) = meta.fetch_with_keepalive(ModrinthProjectMetadataItem(project), force_reload).await;
                            (result.map(MetadataResult::ModrinthProjectResult), handle)
                        },
                        bridge::meta::MetadataRequest::ModrinthChangelog(ref request) => {
                            let (result, handle) = meta.fetch_with_keepalive(ModrinthChangelogMetadataItem(request), force_reload).await;
                            (result.map(MetadataResult::ModrinthChangelogResult), handle)
                        },
                        bridge::meta::MetadataRequest::CurseforgeSearch(ref search) => {
                            let (result, handle) = meta.fetch_with_keepalive(CurseforgeSearchMetadataItem(search), force_reload).await;
                            (result.map(MetadataResult::CurseforgeSearchResult), handle)
                        },
                        bridge::meta::MetadataRequest::CurseforgeGetModFiles(ref request) => {
                            let (result, handle) = meta.fetch_with_keepalive(CurseforgeGetModFilesMetadataItem(request), force_reload).await;
                            (result.map(MetadataResult::CurseforgeGetModFilesResult), handle)
                        },
                        bridge::meta::MetadataRequest::CurseforgeChangelog(ref request) => {
                            let (result, handle) = meta.fetch_with_keepalive(CurseforgeChangelogMetadataItem(request), force_reload).await;
                            (result.map(MetadataResult::CurseforgeChangelogResult), handle)
                        },
                    };
                    let result = result.map_err(|err| format!("{}", err).into());
                    send.send(MessageToFrontend::MetadataResult {
                        request,
                        result,
                        keep_alive_handle
                    });
                });
            },
            MessageToBackend::RequestLoadWorlds { id } => {
                tokio::task::spawn(Instance::load_worlds(self.clone(), id));
            },
            MessageToBackend::ListWorldBackups { id, world_dir, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.list_world_backups(id, &world_dir));
                });
            },
            MessageToBackend::CreateWorldBackup { id, world_dir, label, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.create_world_backup(id, &world_dir, label.as_deref()));
                });
            },
            MessageToBackend::RestoreWorldBackup { id, world_dir, backup_id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.restore_world_backup(id, &world_dir, &backup_id));
                });
            },
            MessageToBackend::DeleteWorldBackup { id, world_dir, backup_id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.delete_world_backup(id, &world_dir, &backup_id));
                });
            },
            MessageToBackend::PlanAuroraUpdates { channel } => {
                let this = self.clone();
                tokio::spawn(async move {
                    send_preview(channel, this.plan_aurora_updates()).await;
                });
            },
            MessageToBackend::ApplyAuroraUpdateBatch { items, conflict_resolution, modal_action, channel } => {
                let this = self.clone();
                tokio::spawn(async move {
                    _ = channel.send(this.apply_aurora_update_batch(items, conflict_resolution, modal_action).await);
                });
            },
            MessageToBackend::ListRestorePoints { id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.list_restore_points(id));
                });
            },
            MessageToBackend::CreateRestorePoint { id, label, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.create_restore_point(id, label.as_deref()));
                });
            },
            MessageToBackend::PreviewRestorePoint { id, point_id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.preview_restore_point(id, &point_id));
                });
            },
            MessageToBackend::RestoreRestorePoint { id, point_id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.restore_restore_point(id, &point_id));
                });
            },
            MessageToBackend::DeleteRestorePoint { id, point_id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.delete_restore_point(id, &point_id));
                });
            },
            MessageToBackend::RunBenchmark { id, request, modal_action, channel } => {
                let this = self.clone();
                tokio::spawn(async move {
                    let result = this.run_benchmark(id, request, modal_action.clone()).await;
                    match &result {
                        Ok(_) => modal_action.set_finished(),
                        Err(error) => modal_action.set_finished_with_error(error.clone()),
                    }
                    _ = channel.send(result);
                });
            },
            MessageToBackend::GetBenchmarkHistory { id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.benchmark_history(id));
                });
            },
            MessageToBackend::RequestLoadServers { id } => {
                tokio::task::spawn(Instance::load_servers(self.clone(), id));
            },
            MessageToBackend::CheckServerConnection {
                id,
                address,
                mut channel,
            } => {
                let backend = self.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = channel.closed() => {},
                        result = backend.server_list_pinger.check_connection(&backend, id, address) => {
                            let _ = channel.send(result);
                        },
                    }
                });
            },
            MessageToBackend::ReorderServers { id, from_index, to_index } => {
                tokio::task::spawn(Instance::reorder_servers(self.clone(), id, from_index, to_index));
            },
            MessageToBackend::RequestLoadContentFolder { id, content_folder } => {
                tokio::task::spawn(Instance::load_content(self.clone(), id, content_folder));
            },
            MessageToBackend::CreateInstance { name, version, loader, icon } => {
                self.create_instance(&name, &version, loader, icon);
            },
            MessageToBackend::CreateAuroraInstance { name, version, include_ephemera, icon, modal_action } => {
                let this = self.clone();
                tokio::spawn(async move {
                    this.create_aurora_instance(name, version, include_ephemera, icon, modal_action).await;
                });
            },
            MessageToBackend::GetAuroraInstanceStatus { id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.get_aurora_instance_status(id));
                });
            },
            MessageToBackend::PreviewAddAuroraProduct { id, product, channel } => {
                let this = self.clone();
                tokio::spawn(async move {
                    send_preview(channel, this.preview_add_aurora_product(id, product).map_err(Arc::from)).await;
                });
            },
            MessageToBackend::AddAuroraProduct { id, product, conflict_resolution, modal_action } => {
                let this = self.clone();
                tokio::spawn(async move {
                    this.add_aurora_product(id, product, conflict_resolution, modal_action).await;
                });
            },
            MessageToBackend::PreviewAuroraUpdate { id, content_id, channel } => {
                let this = self.clone();
                tokio::spawn(async move {
                    send_preview(channel, this.preview_aurora_update(id, content_id).map_err(Arc::from)).await;
                });
            },
            MessageToBackend::ApplyAuroraUpdate { id, content_id, conflict_resolution, modal_action } => {
                let this = self.clone();
                tokio::spawn(async move {
                    this.apply_aurora_update(id, content_id, conflict_resolution, modal_action).await;
                });
            },
            MessageToBackend::RollbackAuroraProduct { id, product, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.rollback_aurora_product(id, product));
                });
            },
            MessageToBackend::DiscardAuroraRollback { id, product, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.discard_aurora_rollback(id, product));
                });
            },
            MessageToBackend::SetModsEnabledByFilename { id, file_names, enabled } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || this.set_mods_enabled_by_filename(id, &file_names, enabled));
            },
            MessageToBackend::SetModsEnabled { id, changes } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || this.set_mods_enabled(id, &changes));
            },
            MessageToBackend::DeleteInstance { id } => {
                let this = self.clone();
                tokio::task::spawn(async move {
                    let Ok(_maintenance) = this.maintenance.try_acquire() else {
                        this.send.send_warning("Another maintenance operation is active.");
                        return;
                    };
                    let root_path = {
                        let instance_state = this.instance_state.read();
                        let Some(instance) = instance_state.instances.get(id) else {
                            return;
                        };
                        if instance.is_running_or_launching() {
                            this.send.send_warning("Cannot delete an instance while it is running");
                            return;
                        }
                        instance.root_path.clone()
                    };

                    // Only ever delete inside the instances directory. A linked instance (stored
                    // elsewhere) loses only its link; the recursive delete never follows a link.
                    let contained = root_path.parent() == Some(this.directories.instances_dir.as_ref());
                    let link = match std::fs::symlink_metadata(&root_path) {
                        Ok(meta) if crate::storage::is_reparse_or_symlink(&meta) => true,
                        Ok(meta) if meta.is_dir() => false,
                        _ => {
                            this.send.send_error("Unable to delete instance folder: it is not a folder");
                            return;
                        },
                    };
                    if !contained {
                        log::error!("Refused to delete instance folder {root_path:?}: outside the instances directory");
                        this.send.send_error("Refused to delete instance folder: it is outside the instances folder");
                        return;
                    }

                    // The instance lock is not held across the (potentially slow) delete
                    let result = tokio::task::spawn_blocking(move || {
                        if link {
                            std::fs::remove_dir(&root_path).or_else(|_| std::fs::remove_file(&root_path))
                        } else {
                            std::fs::remove_dir_all(&root_path)
                        }
                    }).await;
                    match result {
                        Ok(Ok(())) => {},
                        Ok(Err(err)) => this.send.send_error(format!("Unable to delete instance folder: {}", err)),
                        Err(err) => this.send.send_error(format!("Unable to delete instance folder: {}", err)),
                    }
                });
            },
            MessageToBackend::DuplicateInstance { id, name, modal_action } => {
                let Some(_job) = self.quit_coordinator.start_job() else { return };
                let backend = self.clone();
                tokio::task::spawn(async move {
                    let _job = _job;
                    crate::duplicate::duplicate_instance(backend, id, &name, modal_action).await;
                });
            },
            MessageToBackend::ExportInstance { id, format, options, output, modal_action } => {
                let Some(_job) = self.quit_coordinator.start_job() else { return };
                let backend = self.clone();
                tokio::task::spawn(async move {
                    let _job = _job;
                    crate::export::export_instance(backend, id, format, options, output, modal_action).await;
                });
            },
            MessageToBackend::RenameInstance { id, name } => {
                self.rename_instance(id, &name).await;
            },
            MessageToBackend::SetInstanceMinecraftVersion { id, version } => {
                let Ok(_maintenance) = self.maintenance.try_acquire() else {
                    self.send.send_warning("Another maintenance operation is active.");
                    return;
                };
                if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                    instance.configuration.modify(|configuration| {
                        configuration.minecraft_version = version;
                    });
                }
            },
            MessageToBackend::SetInstanceLoader { id, loader } => {
                let Ok(_maintenance) = self.maintenance.try_acquire() else {
                    self.send.send_warning("Another maintenance operation is active.");
                    return;
                };
                if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                    instance.configuration.modify(|configuration| {
                        configuration.loader = loader;
                        configuration.preferred_loader_version = None;
                    });
                }
            },
            MessageToBackend::SetInstancePreferredAccount { id, account } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                       instance.configuration.modify(|configuration| {
                           configuration.preferred_account = account;
                      });
                 }
            }
            MessageToBackend::SetInstancePreferredLoaderVersion { id, loader_version } => {
                let Ok(_maintenance) = self.maintenance.try_acquire() else {
                    self.send.send_warning("Another maintenance operation is active.");
                    return;
                };
                if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                    instance.configuration.modify(|configuration| {
                        configuration.preferred_loader_version = loader_version.map(Ustr::from);
                    });
                }
            },
            MessageToBackend::SetInstanceUpdateChannel { id, update_channel } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                    instance.configuration.modify(|configuration| {
                        configuration.update_channel = update_channel;
                    });
                }
            },
            MessageToBackend::SetInstanceDisableFileSyncing { id, disable_file_syncing } => {
                let mut should_apply = false;
                if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                    instance.configuration.modify(|configuration| {
                        configuration.disable_file_syncing = disable_file_syncing;
                    });
                    should_apply = instance.processes.is_empty() && instance.closing_processes.is_empty();
                }
                if should_apply {
                    self.spawn_apply_syncing_to_instances(vec![id]);
                }
            },
            MessageToBackend::SetInstanceSandboxing { id, sandbox } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.sandbox = sandbox;
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceMemory { id, memory } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.memory = Some(memory);
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstancePerformanceMode { id, mode } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.performance_mode = mode;
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceReduceJavaWorkers { id, enabled } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.try_modify(|config| config.reduce_java_workers = enabled)
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceWindow { id, window } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.window = (!window.is_default()).then_some(window);
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceWrapperCommand { id, wrapper_command } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.wrapper_command = Some(wrapper_command);
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceJvmFlags { id, jvm_flags } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.jvm_flags = Some(jvm_flags);
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceJvmBinary { id, jvm_binary } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.jvm_binary = Some(jvm_binary);
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceLinuxWrapper { id, linux_wrapper } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.linux_wrapper = Some(linux_wrapper);
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceSystemLibraries { id, system_libraries } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(id)
                    && let Err(err) = instance.configuration.modify_reported(|configuration| {
                        configuration.system_libraries = Some(system_libraries);
                    })
                {
                    log::error!("Failed to save instance configuration: {err:?}");
                    self.send.send_error("Could not save instance settings to disk.");
                }
            },
            MessageToBackend::SetInstanceIcon { id, icon } => {
                let root_path = if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                    let root_path = instance.root_path.clone();
                    instance.configuration.modify(|configuration| {
                        configuration.instance_fallback_icon = None;
                        if let Some(EmbeddedOrRaw::Embedded(ref e)) = icon {
                            configuration.instance_fallback_icon = Some(Ustr::from(e));
                        }
                    });
                    root_path
                } else {
                    return;
                };

                match icon {
                    Some(EmbeddedOrRaw::Raw(image_bytes)) => {
                        if let Ok(format) = image::guess_format(&*image_bytes) {
                            if format == image::ImageFormat::Png {
                                let icon_path = root_path.join("icon.png");
                                if let Err(err) = crate::fs::write_safe(&icon_path, &*image_bytes) {
                                    log::error!("Unable to save instance icon: {:?}", err);
                                    self.send.send_error("Unable to save instance icon");
                                    return;
                                }
                                if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                                    instance.icon = Some(image_bytes);
                                    self.send.send(instance.create_modify_message());
                                }
                            } else {
                                self.send.send_error("Unable to apply icon: only pngs are supported");
                            }
                        } else {
                            self.send.send_error("Unable to apply icon: unknown format");
                        }
                    },
                    Some(EmbeddedOrRaw::Embedded(_)) => {
                        let icon_path = root_path.join("icon.png");
                        if icon_path.exists() {
                            let _ = std::fs::remove_file(&icon_path);
                        }
                        if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                            instance.icon = None;
                            self.send.send(instance.create_modify_message());
                        }
                    },
                    None => {
                        let icon_path = root_path.join("icon.png");
                        if icon_path.exists() {
                            let _ = std::fs::remove_file(&icon_path);
                        }
                        if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                            instance.icon = None;
                            self.send.send(instance.create_modify_message());
                        }
                    },
                }
            },
            MessageToBackend::KillInstance { id } => self.kill_instance(id),
            MessageToBackend::CheckPlayReadiness { id, quick_play, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.check_play_readiness(id, quick_play));
                });
            },
            MessageToBackend::StartInstanceByName { name, quick_play } => {
                let mut id = None;

                for instance in self.instance_state.read().instances.iter() {
                    if instance.name == &name {
                        id = Some(instance.id);
                        break;
                    } else if instance.name.eq_ignore_ascii_case(&name) {
                        id = Some(instance.id);
                    }
                }

                if let Some(id) = id {
                    let this = self.clone();
                    tokio::spawn(async move {
                        let state = this.clone();
                        let target = quick_play.clone();
                        let Ok(readiness) = tokio::task::spawn_blocking(move || state.check_play_readiness(id, target)).await else {
                            return;
                        };
                        for notice in readiness.notices {
                            this.send.send(MessageToFrontend::PlayReadinessNotice(notice));
                        }
                        if readiness.ready {
                            this.start_instance(id, quick_play, false, None, Default::default(), None).await;
                        }
                    });
                }
            },
            MessageToBackend::StartInstance {
                id,
                quick_play,
                offline,
                live_game_output,
                modal_action,
            } => {
                let this = self.clone();
                tokio::spawn(async move {
                    this.start_instance(id, quick_play, offline, live_game_output, modal_action, None).await;
                });
            },
            MessageToBackend::StartQuickplayInstance {
                preset,
                minecraft_version,
                quick_play,
                live_game_output,
                modal_action
            } => {
                let this = self.clone();
                tokio::spawn(async move {
                    let Some(id) = this.setup_quickplay_instance(preset, minecraft_version, &modal_action).await else {
                        return;
                    };
                    this.start_instance(id, quick_play, false, live_game_output, modal_action, None).await;
                });
            },
            MessageToBackend::SetContentEnabled { id, content_ids: mod_ids, enabled } => {
                let Ok(_maintenance) = self.maintenance.try_acquire() else {
                    self.send.send_warning("Another maintenance operation is active.");
                    return;
                };
                let (mods_dir, newly_enabled_mods, cannot_modify_while_running) = {
                    let mut instance_state = self.instance_state.write();
                    let Some(instance) = instance_state.instances.get_mut(id) else {
                        return;
                    };

                    let mods_dir = instance.dot_minecraft_path.join("mods");
                    let mut newly_enabled_mods = Vec::new();
                    let mut cannot_modify_while_running = false;

                    for mod_id in mod_ids {
                        if let Some((instance_mod, folder)) = instance.try_get_content(mod_id) {
                            if instance_mod.enabled == enabled {
                                continue;
                            }

                            if folder == ContentFolder::Mods {
                                if instance.is_running_or_launching() {
                                    cannot_modify_while_running = true;
                                    continue;
                                }
                                let Some(file_name) = instance_mod.path.file_name().and_then(|name| name.to_str()) else {
                                    continue;
                                };
                                match crate::aurora_mods::set_mod_enabled_in_dir(&mods_dir, file_name, enabled) {
                                    Ok(true) if enabled => {
                                        let enabled_name = crate::aurora_mods::strip_disabled_suffix(file_name);
                                        newly_enabled_mods.push(enabled_name.unwrap_or(file_name).to_owned());
                                    },
                                    Ok(_) => {},
                                    Err(err) => self.send.send_warning(err),
                                }
                                continue;
                            }

                            if let Err(err) = crate::aurora_mods::set_content_enabled_at(&instance_mod.path, enabled) {
                                self.send.send_warning(err);
                            }
                        }
                    }

                    (mods_dir, newly_enabled_mods, cannot_modify_while_running)
                };

                if cannot_modify_while_running {
                    self.send.send_warning("Cannot modify mods folder while instance is running");
                }
                if !newly_enabled_mods.is_empty() {
                    let this = self.clone();
                    tokio::task::spawn_blocking(move || {
                        this.warn_post_enable_aurora_conflicts(&mods_dir, &newly_enabled_mods);
                    });
                }
            },
            MessageToBackend::SetContentChildEnabled { id, content_id: mod_id, child_id, child_name, child_filename, disabled_default, enabled } => {
                let mut instance_state = self.instance_state.write();
                if let Some(instance) = instance_state.instances.get_mut(id)
                    && let Some((instance_mod, folder)) = instance.try_get_content(mod_id)
                {
                    let Some(aux_path) = crate::fs::pandora_aux_path_for_content(instance_mod) else {
                        return;
                    };

                    if folder == ContentFolder::Mods && !instance.processes.is_empty() {
                        self.send.send_warning("Cannot modify mods folder while instance is running");
                        return;
                    }

                    let mut aux: AuxiliaryContentMeta = crate::fs::read_json(&aux_path).unwrap_or_default();

                    let mut changed = false;

                    if disabled_default {
                        if enabled {
                            if let Some(child_id) = child_id {
                                changed |= aux.disabled_children.enabled_ids.insert(child_id);
                            } else if let Some(child_name) = child_name {
                                changed |= aux.disabled_children.enabled_names.insert(child_name);
                            } else {
                                changed |= aux.disabled_children.enabled_filenames.insert(child_filename);
                            }
                        } else {
                            if let Some(child_id) = child_id {
                                changed |= aux.disabled_children.enabled_ids.remove(&child_id);
                            }
                            if let Some(child_name) = child_name {
                                changed |= aux.disabled_children.enabled_names.remove(&child_name);
                            }
                            changed |= aux.disabled_children.enabled_filenames.remove(&child_filename);
                        }
                    } else {
                        if enabled {
                            if let Some(child_id) = child_id {
                                changed |= aux.disabled_children.disabled_ids.remove(&child_id);
                            }
                            if let Some(child_name) = child_name {
                                changed |= aux.disabled_children.disabled_names.remove(&child_name);
                            }
                            changed |= aux.disabled_children.disabled_filenames.remove(&child_filename);
                        } else {
                            if let Some(child_id) = child_id {
                                changed |= aux.disabled_children.disabled_ids.insert(child_id);
                            } else if let Some(child_name) = child_name {
                                changed |= aux.disabled_children.disabled_names.insert(child_name);
                            } else {
                                changed |= aux.disabled_children.disabled_filenames.insert(child_filename);
                            }
                        }
                    }

                    if changed {
                        let bytes = match serde_json::to_vec(&aux) {
                            Ok(bytes) => bytes,
                            Err(err) => {
                                log::error!("Unable to serialize AuxiliaryContentMeta: {err:?}");
                                self.send.send_error("Unable to serialize AuxiliaryContentMeta");
                                return;
                            },
                        };
                        if let Err(err) = crate::fs::write_safe(&aux_path, &bytes) {
                            log::error!("Unable to save aux meta: {err:?}");
                            self.send.send_error("Unable to save aux meta");
                        }
                    }
                }
            },
            MessageToBackend::DownloadContentChildren { id, content_id, modal_action } => {
                let (summary, loader, minecraft_version) = {
                    let mut instance_state = self.instance_state.write();
                    let Some(instance) = instance_state.instances.get_mut(id) else {
                        return;
                    };
                    let Some((summary, _)) = instance.try_get_content(content_id) else {
                        return;
                    };
                    let summary = summary.clone();
                    let configuration = instance.configuration.get();
                    (summary, configuration.loader, configuration.minecraft_version)
                };

                let this = self.clone();
                tokio::spawn(async move {
                    this.download_modpack_children(&summary, loader, minecraft_version, &modal_action).await;
                    if let Some(instance) = this.instance_state.write().instances.get_mut(id) {
                        let mut changes = FolderChanges::no_changes();
                        changes.dirty_path(summary.path);
                        instance.mark_content_dirty(&this, ContentFolder::Mods, changes, true);
                    }
                    modal_action.set_finished();
                    this.send.send(MessageToFrontend::Refresh);
                });
            },
            MessageToBackend::DownloadAllMetadata => {
                self.download_all_metadata().await;
            },
            MessageToBackend::InstallContent { content, modal_action } => {
                let Some(_job) = self.quit_coordinator.start_job() else { return };
                let this = self.clone();

                tokio::spawn(async move {
                    let _job = _job;
                    this.install_content(content, modal_action.clone()).await;
                    modal_action.set_finished();
                    this.send.send(MessageToFrontend::Refresh);
                });
            },
            MessageToBackend::CreateInstanceFromFile { file, modal_action } => {
                let Some(_job) = self.quit_coordinator.start_job() else { return };
                let metadata = self.mod_metadata_manager.clone();
                let source = file.clone();
                let scan = self.gameplay.run_file_work(move |_| metadata.get_path(&source));
                let summary = match modal_action.cancellable_download(scan).await {
                    Some(Ok(summary)) => summary,
                    Some(Err(error)) => {
                        log::error!("Modpack scan stopped: {error}");
                        modal_action.set_finished_with_error("The modpack could not be read.".into());
                        return;
                    },
                    None => {
                        modal_action.set_finished();
                        return;
                    },
                };

                // right now only .mrpack importing is used
                let ContentType::ModrinthModpack { dependencies, .. } = &summary.extra else {
                    modal_action.set_finished_with_error("Not a .mrpack file".into());
                    return;
                };

                let Some(name) = summary.name.clone() else {
                    modal_action.set_finished_with_error("Unable to determine name from modpack".into());
                    return;
                };

                let mut minecraft_version = None;
                let mut loader = Loader::Vanilla;
                for (key, value) in dependencies {
                    match &**key {
                        "forge" => loader = Loader::Forge,
                        "neoforge" => loader = Loader::NeoForge,
                        "fabric-loader" => loader = Loader::Fabric,
                        "minecraft" => minecraft_version = Some(value.clone()),
                        _ => {}
                    }
                }

                let Some(minecraft_version) = minecraft_version else {
                    modal_action.set_finished_with_error("Unable to determine minecraft version from modpack".into());
                    return;
                };

                let content_install = ContentInstall {
                    target: InstallTarget::NewInstance { name: Some(name) },
                    loader,
                    minecraft_version: minecraft_version.into(),
                    files: Arc::from([
                        ContentInstallFile {
                            replace_old: None,
                            path: ContentInstallPath::Automatic,
                            download: ContentDownload::File { path: file },
                            content_source: ContentSource::Manual,
                            reason: ContentInstallReason::Standalone,
                        }
                    ]),
                };

                let this = self.clone();

                tokio::spawn(async move {
                    let _job = _job;
                    this.install_content(content_install, modal_action.clone()).await;
                    modal_action.set_finished();
                    this.send.send(MessageToFrontend::Refresh);
                });
            },
            MessageToBackend::DeleteContent { id, content_ids: mod_ids } => {
                let Ok(_maintenance) = self.maintenance.try_acquire() else {
                    self.send.send_warning("Another maintenance operation is active.");
                    return;
                };
                let mut instance_state = self.instance_state.write();
                let Some(instance) = instance_state.instances.get_mut(id) else {
                    self.send.send_error("Unable to find instance, unknown id");
                    return;
                };

                let mut cannot_modify_while_running = false;

                for mod_id in mod_ids {
                    let Some((instance_mod, folder)) = instance.try_get_content(mod_id) else {
                        self.send.send_error("Unable to delete mod, invalid id");
                        continue;
                    };

                    if folder == ContentFolder::Mods && !instance.processes.is_empty() {
                        cannot_modify_while_running = true;
                        continue;
                    }

                    _ = std::fs::remove_file(&instance_mod.path);

                    if let Some(aux_path) = crate::fs::pandora_aux_path_for_content(&instance_mod) {
                        _ = std::fs::remove_file(aux_path);
                    }
                }

                if cannot_modify_while_running {
                    self.send.send_warning("Cannot modify mods folder while instance is running");
                }
            },
            MessageToBackend::UpdateCheck { instance: id, modal_action } => {
                let this = self.clone();
                tokio::task::spawn(async move {
                    let (loader, version, update_channel) = if let Some(instance) = this.instance_state.write().instances.get_mut(id) {
                        let configuration = instance.configuration.get();
                        (configuration.loader, configuration.minecraft_version, configuration.update_channel)
                    } else {
                        this.send.send_error("Can't update instance, unknown id");
                        modal_action.set_finished_with_error("Can't update instance, unknown id".into());
                        return;
                    };

                    let mut content = Vec::new();
                    for folder in ContentFolder::iter() {
                        let Some(summaries) = Instance::load_content(this.clone(), id, folder).await else {
                            modal_action.set_finished();
                            return;
                        };
                        content.extend_from_slice(&*summaries);
                    }

                    let installed_fabric_api: Option<Arc<str>> = content
                        .iter()
                        .find(|summary| summary.enabled && summary.content_summary.id.as_deref() == Some("fabric-api"))
                        .map(|summary| summary.content_summary.version_str.clone());
                    let installed_fabric_api = &installed_fabric_api;

                    let instance_modrinth_loader = loader.as_modrinth_loader();
                    if instance_modrinth_loader == ModrinthLoader::Unknown {
                        modal_action.set_finished_with_error("Unable to update instance, unsupported loader".into());
                        return;
                    }

                    let tracker = modal_action.push_tracker("Checking content".into());
                    tracker.set_total(content.len());

                    let semaphore = Semaphore::new(24);

                    let meta = this.meta.clone();

                    let mut futures = Vec::new();

                    struct UpdateResult {
                        mod_summary: Arc<ContentSummary>,
                        action: ContentUpdateAction,
                    }

                    { // Scope is needed so await doesn't complain about the non-send RwLockReadGuard
                        let sources = this.mod_metadata_manager.read_content_sources();
                        for summary in content.iter() {
                            let source = sources.get(&summary.content_summary.hash);
                            let semaphore = &semaphore;
                            let meta = &meta;
                            let tracker = &tracker;
                            let this_ref = &this;
                            let aurora_product = summary.content_summary.id.as_deref().and_then(aurora::Product::from_mod_id);
                            if aurora_product.is_some() && !this_ref.manual_updates.load(Ordering::Acquire) {
                                tracker.add_count(1);
                                continue;
                            }
                            futures.push(async move {
                                if let Some(product) = aurora_product {
                                    let installed = &summary.content_summary.version_str;
                                    let action = this_ref.check_aurora_update(product, installed, version, installed_fabric_api.as_deref()).await;
                                    tracker.add_count(1);
                                    return Ok(action);
                                }
                                match source {
                                    ContentSource::Manual => {
                                        tracker.add_count(1);
                                        Ok(ContentUpdateAction::ManualInstall)
                                    },
                                    ContentSource::ModrinthUnknown | ContentSource::ModrinthProject { .. } => {
                                        let permit = semaphore.acquire().await.unwrap();

                                        let sha1: Arc<str> = hex::encode(summary.content_summary.hash).into();
                                        let result = async {
                                            for &version_types in update_channel.modrinth_version_types_with_fallback().iter() {
                                                let fetch_result = match &summary.content_summary.extra {
                                                    ContentType::ModrinthModpack { .. } => {
                                                        meta.fetch(ModrinthV3VersionUpdateMetadataItem {
                                                            sha1: sha1.clone(),
                                                            params: VersionV3UpdateParameters {
                                                                loaders: ["mrpack".into()].into(),
                                                                loader_fields: VersionV3LoaderFields {
                                                                    mrpack_loaders: [instance_modrinth_loader].into(),
                                                                    game_versions: [version].into(),
                                                                },
                                                                version_types,
                                                            },
                                                        }).await
                                                    },
                                                    extra => {
                                                        let loaders = extra.modrinth_loaders(instance_modrinth_loader);
                                                        meta.fetch(ModrinthVersionUpdateMetadataItem {
                                                            sha1: sha1.clone(),
                                                            params: VersionUpdateParameters {
                                                                loaders,
                                                                game_versions: [version].into(),
                                                                version_types,
                                                            }
                                                        }).await
                                                    },
                                                };

                                                if !matches!(fetch_result, Err(MetaLoadError::NonOK(404))) {
                                                    return fetch_result;
                                                }
                                            }

                                            Err(MetaLoadError::NonOK(404))
                                        }.await;

                                        drop(permit);

                                        tracker.add_count(1);

                                        if let Err(MetaLoadError::NonOK(404)) = result {
                                            return Ok(ContentUpdateAction::ErrorNotFound);
                                        }

                                        let result = result?;

                                        if let ContentSource::ModrinthProject { ref project_id } = source {
                                            if &result.0.project_id != project_id {
                                                log::error!("Refusing to update {:?}, mismatched project ids: expected {}, got {}",
                                                    summary.content_summary.hash, project_id, &result.0.project_id);
                                                return Ok(ContentUpdateAction::ErrorNotFound);
                                            }
                                        }

                                        let install_file = result
                                            .0
                                            .files
                                            .iter()
                                            .find(|file| file.primary)
                                            .unwrap_or(result.0.files.first().unwrap());

                                        let mut latest_hash = [0u8; 20];
                                        let Ok(_) = hex::decode_to_slice(&*install_file.hashes.sha1, &mut latest_hash) else {
                                            return Ok(ContentUpdateAction::ErrorInvalidHash);
                                        };

                                        if latest_hash == summary.content_summary.hash {
                                            Ok(ContentUpdateAction::AlreadyUpToDate)
                                        } else {
                                            Ok(ContentUpdateAction::Modrinth {
                                                file: install_file.clone(),
                                                project_id: result.0.project_id.clone(),
                                            })
                                        }
                                    },
                                    ContentSource::CurseforgeProject { project_id } => {
                                        let permit = semaphore.acquire().await.unwrap();

                                        let mod_loader_type = summary.content_summary.extra.curseforge_loader().map(|loader| loader as u32);

                                        let result = async {
                                            for &release_types in update_channel.curseforge_release_types_with_fallback().iter() {
                                                let fetch_result = meta.fetch(CurseforgeGetModFilesMetadataItem(
                                                    &CurseforgeGetModFilesRequest {
                                                        mod_id: project_id,
                                                        game_version: Some(version),
                                                        mod_loader_type,
                                                        release_types: Some(release_types),
                                                        page_size: Some(1)
                                                    }
                                                )).await;

                                                if match &fetch_result {
                                                    Err(MetaLoadError::NonOK(404)) => false,
                                                    Ok(files) => !files.data.is_empty(),
                                                    Err(_) => true,
                                                } {
                                                    return fetch_result;
                                                }
                                            }

                                            Err(MetaLoadError::NonOK(404))
                                        }.await;

                                        drop(permit);

                                        tracker.add_count(1);

                                        if let Err(MetaLoadError::NonOK(404)) = result {
                                            return Ok(ContentUpdateAction::ErrorNotFound);
                                        }

                                        let result = result?;

                                        let Some(file) = result.data.first() else {
                                            return Ok(ContentUpdateAction::ErrorNotFound);
                                        };

                                        if file.mod_id != project_id {
                                            log::error!("Refusing to update {:?}, mismatched project ids: expected {}, got {}",
                                                summary.content_summary.hash, project_id, file.mod_id);
                                            return Ok(ContentUpdateAction::ErrorNotFound);
                                        }

                                        let sha1 = file.hashes.iter()
                                            .find(|hash| hash.algo == 1).map(|hash| &hash.value);
                                        let Some(sha1) = sha1 else {
                                            return Ok(ContentUpdateAction::ErrorInvalidHash);
                                        };

                                        let mut latest_hash = [0u8; 20];
                                        let Ok(_) = hex::decode_to_slice(&**sha1, &mut latest_hash) else {
                                            return Ok(ContentUpdateAction::ErrorInvalidHash);
                                        };

                                        if latest_hash == summary.content_summary.hash {
                                            Ok(ContentUpdateAction::AlreadyUpToDate)
                                        } else {
                                            Ok(ContentUpdateAction::Curseforge {
                                                file: file.clone(),
                                                project_id,
                                            })
                                        }
                                    }
                                }
                            }.map_ok(|action| UpdateResult {
                                mod_summary: summary.content_summary.clone(),
                                action,
                            }));
                        }
                    }

                    let results: Result<Vec<UpdateResult>, MetaLoadError> = futures::future::try_join_all(futures).await;

                    match results {
                        Ok(updates) => {
                            let mut meta_updates = this.mod_metadata_manager.updates.write();

                            for update in updates {
                                meta_updates.insert(ContentUpdateKey {
                                    hash: update.mod_summary.hash,
                                    loader,
                                    version,
                                }, update.action);
                            }

                            drop(meta_updates);

                            if let Some(instance) = this.instance_state.write().instances.get_mut(id) {
                                for content_folder in ContentFolder::iter() {
                                    instance.mark_content_dirty(&this, content_folder, FolderChanges::all_dirty(), true);
                                }
                            }
                        },
                        Err(error) => {
                            tracker.set_finished(ProgressTrackerFinishType::Error);
                            modal_action.set_finished_with_error(format!("Error checking for updates: {}", error).into());
                            return;
                        },
                    }

                    tracker.set_finished(ProgressTrackerFinishType::Normal);
                    modal_action.set_finished();
                });
            },
            MessageToBackend::UpdateContent { instance: id, content_id: mod_id, modal_action } => {
                if self.has_aurora_update(id, mod_id) {
                    modal_action.set_finished_with_error("Review the Aurora update before applying it.".into());
                    return;
                }

                let content_install = if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                    let configuration = instance.configuration.get();
                    let (loader, minecraft_version) = (configuration.loader, configuration.minecraft_version);
                    let Some((mod_summary, _)) = instance.try_get_content(mod_id) else {
                        self.send.send_error("Can't update mod in instance, unknown mod id");
                        modal_action.set_finished();
                        return;
                    };

                    let Some(update_info) = self.mod_metadata_manager.updates.read().get(&ContentUpdateKey {
                        hash: mod_summary.content_summary.hash,
                        loader: loader,
                        version: minecraft_version
                    }).cloned() else {
                        self.send.send_error("Can't update mod in instance, missing update action");
                        modal_action.set_finished();
                        return;
                    };

                    match update_info {
                        ContentUpdateAction::ErrorNotFound => {
                            self.send.send_error("Can't update mod in instance, 404 not found");
                            modal_action.set_finished();
                            return;
                        },
                        ContentUpdateAction::ErrorInvalidHash => {
                            self.send.send_error("Can't update mod in instance, returned invalid hash");
                            modal_action.set_finished();
                            return;
                        },
                        ContentUpdateAction::AlreadyUpToDate => {
                            self.send.send_error("Can't update mod in instance, already up-to-date");
                            modal_action.set_finished();
                            return;
                        },
                        ContentUpdateAction::ManualInstall => {
                            self.send.send_error("Can't update mod in instance, mod was manually installed");
                            modal_action.set_finished();
                            return;
                        },
                        ContentUpdateAction::Modrinth { file, project_id } => {
                            let mut path = mod_summary.path.with_file_name(&*file.filename);
                            if !mod_summary.enabled {
                                path.add_extension("disabled");
                            }

                            let mut hash = [0u8; 20];
                            let Ok(_) = hex::decode_to_slice(&*file.hashes.sha1, &mut hash) else {
                                log::warn!("File {} has invalid sha1: {}", file.filename, file.hashes.sha1);
                                return;
                            };

                            debug_assert!(path.is_absolute());
                            ContentInstall {
                                target: InstallTarget::Instance(id),
                                loader,
                                minecraft_version,
                                files: [ContentInstallFile {
                                    replace_old: Some(mod_summary.path.clone()),
                                    path: bridge::install::ContentInstallPath::Raw(path.into()),
                                    download: ContentDownload::Url {
                                        url: file.url.clone(),
                                        sha1: hash,
                                        size: file.size,
                                    },
                                    content_source: ContentSource::ModrinthProject { project_id },
                                    reason: ContentInstallReason::Update,
                                }].into(),
                            }
                        },
                        ContentUpdateAction::Aurora(_) => {
                            // Aurora content uses ApplyAuroraUpdate after review.
                            modal_action.set_finished();
                            return;
                        },
                        ContentUpdateAction::Curseforge { file, project_id } => {
                            let mut path = mod_summary.path.with_file_name(&*file.file_name);
                            if !mod_summary.enabled {
                                path.add_extension("disabled");
                            }
                            debug_assert!(path.is_absolute());

                            let sha1 = file.hashes.iter()
                                .find(|hash| hash.algo == 1).map(|hash| &hash.value);
                            let Some(sha1) = sha1 else {
                                self.send.send_error("Can't update mod in instance, missing sha1 hash");
                                modal_action.set_finished();
                                return;
                            };

                            let mut hash = [0u8; 20];
                            let Ok(_) = hex::decode_to_slice(&**sha1, &mut hash) else {
                                log::warn!("File {} has invalid sha1: {}", file.file_name, sha1);
                                return;
                            };

                            let Some(url) = file.download_url.clone() else {
                                self.send.send_error("Can't update mod in instance, author has blocked third party downloads");
                                modal_action.set_finished();
                                return;
                            };

                            ContentInstall {
                                target: InstallTarget::Instance(id),
                                loader,
                                minecraft_version,
                                files: [ContentInstallFile {
                                    replace_old: Some(mod_summary.path.clone()),
                                    path: bridge::install::ContentInstallPath::Raw(path.into()),
                                    download: ContentDownload::Url {
                                        url,
                                        sha1: hash,
                                        size: file.file_length as usize,
                                    },
                                    content_source: ContentSource::CurseforgeProject { project_id },
                                    reason: ContentInstallReason::Update,
                                }].into(),
                            }
                        },
                    }
                } else {
                    self.send.send_error("Can't update mod in instance, unknown instance id");
                    modal_action.set_finished();
                    return;
                };

                self.install_content(content_install, modal_action.clone()).await;
                modal_action.set_finished();
                self.send.send(MessageToFrontend::Refresh);
            },
            MessageToBackend::UnzipModpack { id, content_id, modal_action } => {
                let Some(_job) = self.quit_coordinator.start_job() else { return };
                let (summary, loader, minecraft_version, dot_minecraft_dir, mods_dir) = if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
                    let Some((summary, _)) = instance.try_get_content(content_id) else {
                        return;
                    };
                    let summary = summary.clone();

                    let cfg = instance.configuration.get();
                    (summary, cfg.loader, cfg.minecraft_version, instance.dot_minecraft_path.clone(), instance.content_state[ContentFolder::Mods].path.clone())
                } else {
                    return;
                };

                self.unpack_modpack(loader, minecraft_version, &summary, &dot_minecraft_dir, &mods_dir, &modal_action).await;
                modal_action.set_finished();
            },
            MessageToBackend::Sleep5s => {
                tokio::time::sleep(Duration::from_secs(5)).await;
            },
            MessageToBackend::ReadLog { path, send } => {
                let frontend = self.send.clone();
                let serial = AtomicOptionSerial::default();
                // Plain `.log` files (latest.log, debug.log) may still be written by a running game, so keep
                // tailing them. Crash reports and other files are complete and stop at EOF.
                let is_live_log = path
                    .extension()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("log"));

                let file = match std::fs::File::open(&path) {
                    Ok(file) => file,
                    Err(e) => {
                        let error = format!("Unable to read file: {e}");
                        for line in error.split('\n') {
                            let replaced = log_reader::replace(line.trim_ascii_end());
                            if send.send(replaced.into()).await.is_err() {
                                return;
                            }
                        }
                        frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                        return;
                    },
                };

                let mut reader = std::io::BufReader::new(file);
                let Ok(buffer) = reader.fill_buf() else {
                    return;
                };
                if buffer.len() >= 2 && buffer[0] == 0x1F && buffer[1] == 0x8B {
                    const MAX_VIEWER_GZIP_BYTES: u64 = 32 * 1024 * 1024;
                    const MAX_LINE_BYTES: usize = 64 * 1024;
                    let gz_decoder = flate2::bufread::GzDecoder::new(reader).take(MAX_VIEWER_GZIP_BYTES + 1);
                    let mut buf_reader = std::io::BufReader::with_capacity(64 * 1024, gz_decoder);
                    tokio::task::spawn_blocking(move || {
                        let mut raw_line = Vec::new();
                        let mut factory = ArcStrFactory::default();
                        let mut pending_lines = 0usize;
                        let mut total_read = 0u64;
                        loop {
                            raw_line.clear();
                            match read_bounded_line(&mut buf_reader, &mut raw_line, MAX_LINE_BYTES) {
                                Ok(0) => {
                                    if pending_lines > 0 {
                                        frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                    }
                                    return;
                                },
                                Ok(read) => {
                                    total_read = total_read.saturating_add(read as u64);
                                    if total_read > MAX_VIEWER_GZIP_BYTES {
                                        let notice = "... log viewer truncated after 32 MiB of decompressed data ...";
                                        let _ = send.blocking_send(factory.create(notice));
                                        frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                        return;
                                    }
                                    let text = String::from_utf8_lossy(&raw_line);
                                    let replaced = log_reader::replace(text.trim_ascii_end());
                                    if send.blocking_send(factory.create(&replaced)).is_err() {
                                        return;
                                    }
                                    pending_lines += 1;
                                    if pending_lines >= 64 {
                                        pending_lines = 0;
                                        frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                    }
                                },
                                Err(e) => {
                                    let error = format!("Error while reading file: {e}");
                                    for line in error.split('\n') {
                                        let replaced = log_reader::replace(line.trim_ascii_end());
                                        if send.blocking_send(factory.create(&replaced)).is_err() {
                                            return;
                                        }
                                    }
                                    frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                    return;
                                },
                            }
                        }
                    });
                    return;
                }

                let initial_data: Vec<u8> = buffer.into();
                let file = reader.into_inner();
                let mut file_identity = file.metadata().ok().map(file_rotation_identity);
                let mut bytes_read = initial_data.len() as u64;
                let mut reader = tokio::io::BufReader::with_capacity(64 * 1024, tokio::fs::File::from_std(file));

                tokio::task::spawn(async move {
                    let mut factory = ArcStrFactory::default();
                    let mut remaining = initial_data.as_slice();
                    let mut pending_lines = 0usize;
                    while let Some(index) = memchr::memchr(b'\n', remaining) {
                        let line = &remaining[..index+1];
                        remaining = &remaining[index+1..];

                        if send_log_line(&line, &send, &mut factory).await.is_err() {
                            return;
                        }
                        pending_lines += 1;
                        if pending_lines >= 64 {
                            pending_lines = 0;
                            frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                        }
                    }

                    let remaining = remaining.trim_ascii_end();
                    let remaining_len = remaining.len();
                    let mut line = initial_data;
                    if remaining_len == 0 {
                        line.clear();
                    } else {
                        let from = line.len() - remaining_len;
                        line.copy_within(from.., 0);
                        line.truncate(remaining_len);
                    };

                    let mut eof_polls = 0u8;
                    loop {
                        tokio::select! {
                            _ = send.closed() => {
                                return;
                            },
                            read = reader.read_until('\n' as u8, &mut line) => match read {
                                Ok(0) => {
                                    if !is_live_log {
                                        // Static log/crash-report file: flush any final partial line and stop polling.
                                        if !line.is_empty() {
                                            let _ = send_log_line(&line, &send, &mut factory).await;
                                            pending_lines += 1;
                                        }
                                        if pending_lines > 0 {
                                            frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                        }
                                        return;
                                    }
                                    if pending_lines > 0 {
                                        pending_lines = 0;
                                        frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                    }
                                    eof_polls = eof_polls.wrapping_add(1);
                                    if eof_polls % 4 == 0
                                        && let Ok(meta) = tokio::fs::metadata(&path).await
                                    {
                                        let new_identity = file_rotation_identity(meta);
                                        let rotated = new_identity.len < bytes_read
                                            || file_identity
                                                .as_ref()
                                                .is_some_and(|old| old.replaced_by(&new_identity));
                                        if rotated
                                            && let Ok(reopened) = tokio::fs::File::open(&path).await
                                        {
                                            file_identity = reopened.metadata().await.ok().map(file_rotation_identity);
                                            reader = tokio::io::BufReader::with_capacity(64 * 1024, reopened);
                                            bytes_read = 0;
                                            line.clear();
                                            eof_polls = 0;
                                            if send.send(factory.create("--- log restarted ---")).await.is_err() {
                                                return;
                                            }
                                            frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                            continue;
                                        }
                                    }
                                    // EOF reached on a live log; back off polling when quiet.
                                    let poll_delay = if eof_polls >= 6 {
                                        Duration::from_secs(2)
                                    } else {
                                        Duration::from_millis(500)
                                    };
                                    tokio::time::sleep(poll_delay).await;
                                },
                                Ok(read) => {
                                    bytes_read = bytes_read.saturating_add(read as u64);
                                    eof_polls = 0;
                                    if line.last() != Some(&b'\n') {
                                        if !is_live_log {
                                            if send_log_line(&line, &send, &mut factory).await.is_err() {
                                                return;
                                            }
                                            frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                            return;
                                        }
                                        if pending_lines > 0 {
                                            pending_lines = 0;
                                            frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                        }
                                        // Didn't read the full line yet; wait briefly and retry.
                                        tokio::time::sleep(Duration::from_millis(500)).await;
                                        continue;
                                    }

                                    if send_log_line(&line, &send, &mut factory).await.is_err() {
                                        return;
                                    }

                                    pending_lines += 1;
                                    if pending_lines >= 64 {
                                        pending_lines = 0;
                                        frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                    }
                                    line.clear();
                                },
                                Err(e) => {
                                    let error = format!("Error while reading file: {e}");
                                    for line in error.split('\n') {
                                        let replaced = log_reader::replace(line.trim_ascii_end());
                                        if send.send(factory.create(&replaced)).await.is_err() {
                                            return;
                                        }
                                    }
                                    frontend.send_with_serial(MessageToFrontend::Refresh, &serial);
                                    return;
                                },
                            }
                        }
                    }
                });
            },
            MessageToBackend::GetLogFiles { instance: id, channel } => {
                let Some(dot_mc) = self.instance_state.read().instances.get(id).map(|instance| instance.dot_minecraft_path.clone()) else {
                    return;
                };
                tokio::task::spawn_blocking(move || {
                    let mut paths_with_time = Vec::new();
                    let mut total_gzipped_size = 0u64;
                    for (folder, crash_reports) in [("logs", false), ("crash-reports", true)] {
                        let Ok(read_dir) = std::fs::read_dir(dot_mc.join(folder)) else {
                            continue;
                        };
                        for entry in read_dir.flatten() {
                            let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
                                continue;
                            };
                            if !metadata.is_file() || crate::storage::is_reparse_or_symlink(&metadata) {
                                continue;
                            }
                            let filename = entry.file_name();
                            let Some(filename) = filename.to_str() else {
                                continue;
                            };
                            if crash_reports {
                                if !filename.starts_with("crash-") || !filename.ends_with(".txt") {
                                    continue;
                                }
                            } else if filename.ends_with(".log.gz") {
                                total_gzipped_size = total_gzipped_size.saturating_add(metadata.len());
                            } else if !filename.ends_with(".log") {
                                continue;
                            }
                            let created = metadata.created().unwrap_or(SystemTime::UNIX_EPOCH);
                            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                            paths_with_time.push((Arc::from(entry.path()), created.max(modified)));
                        }
                    }
                    paths_with_time.sort_by_key(|(_, t)| *t);
                    let paths = paths_with_time.into_iter().map(|(p, _)| p).rev().collect();
                    let _ = channel.send(LogFiles { paths, total_gzipped_size: total_gzipped_size.min(usize::MAX as u64) as usize });
                });
            },
            MessageToBackend::DiagnoseInstanceCrash { id, log_path, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.diagnose_instance_crash(id, log_path));
                });
            },
            MessageToBackend::GetBisectState { id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.get_bisect_state(id));
                });
            },
            MessageToBackend::StartModBisect { id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.start_mod_bisect(id));
                });
            },
            MessageToBackend::RecordModBisectOutcome { id, crashed, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.record_mod_bisect_outcome(id, crashed));
                });
            },
            MessageToBackend::UndoModBisect { id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.undo_mod_bisect(id));
                });
            },
            MessageToBackend::FinishModBisect { id, keep_culprit_disabled, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.finish_mod_bisect(id, keep_culprit_disabled));
                });
            },
            MessageToBackend::GetImportFromOtherLauncherJob { channel, launcher, path } => {
                let result = crate::launcher_import::get_import_from_other_launcher_job(launcher, path);
                _ = channel.send(result);
            },
            MessageToBackend::GetSyncState { channel } => {
                let groups = self.config.lock().get().sync_groups.clone();
                let state = crate::syncing::get_sync_state(&groups, &mut self.instance_state.write(), &self.directories);
                _ = channel.send(state);
            },
            MessageToBackend::SetSyncing { group, target, is_file, value } => {
                if !crate::syncing::is_valid_target(&target) {
                    self.send.send_warning(format!("Unable to sync {target}: it is not a path inside the instance"));
                    return;
                }
                let groups = {
                    let mut config = self.config.lock();
                    if !config.get().sync_groups.iter().any(|existing| existing.id == group) {
                        return;
                    }
                    config.modify(|config| {
                        if let Some(entry) = config.sync_groups.iter_mut().find(|existing| existing.id == group) {
                            let (set, other_set) =
                                if is_file { (&mut entry.files, &mut entry.folders) } else { (&mut entry.folders, &mut entry.files) };
                            other_set.remove(&target);
                            if value {
                                set.insert(target.clone());
                            } else {
                                set.remove(&target);
                            }
                        }
                    });
                    config.get().sync_groups.clone()
                };
                let Some(entry) = groups.iter().find(|existing| existing.id == group).cloned() else {
                    return;
                };
                let members = crate::syncing::members(&entry, &groups, &mut self.instance_state.write());
                let directories = Arc::clone(&self.directories);
                let send = self.send.clone();
                crate::syncing::enqueue_sync_task(move || {
                    let problems = crate::syncing::run_apply_target(
                        &entry,
                        &members,
                        &target,
                        is_file,
                        value,
                        &directories,
                    );
                    if !problems.is_empty() {
                        send.send_warning(format!(
                            "Some instances could not be updated for {target}:\n{}",
                            problems.join("\n")
                        ));
                    }
                });
            },
            MessageToBackend::CreateSyncGroup { name } => {
                let name = name.trim();
                if name.is_empty() {
                    return;
                }
                let id: Arc<str> = uuid::Uuid::new_v4().simple().to_string()[..12].into();
                self.config.lock().modify(|config| {
                    config.sync_groups.push(schema::backend_config::SyncGroup {
                        id,
                        name: name.into(),
                        join_new: false,
                        ..Default::default()
                    });
                });
            },
            MessageToBackend::RenameSyncGroup { group, name } => {
                let name = name.trim();
                if name.is_empty() {
                    return;
                }
                self.config.lock().modify(|config| {
                    if let Some(entry) = config.sync_groups.iter_mut().find(|existing| existing.id == group) {
                        entry.name = name.into();
                    }
                });
            },
            MessageToBackend::DeleteSyncGroup { group } => {
                // Every member leaves first, keeping a copy of what the group shared.
                let groups = self.config.lock().get().sync_groups.clone();
                let Some(entry) = groups.iter().find(|existing| existing.id == group) else {
                    return;
                };
                let members = crate::syncing::members(entry, &groups, &mut self.instance_state.write());
                if let Some(running) = members.iter().find(|member| member.running) {
                    self.send.send_warning(format!("Close {} before deleting its sync group", running.name));
                    return;
                }
                for member in &members {
                    if let Some(instance) = self.instance_state.write().instances.get_mut(member.id) {
                        instance.configuration.modify(|configuration| {
                            configuration.sync_group = None;
                            configuration.disable_file_syncing = true;
                        });
                    }
                }
                self.config.lock().modify(|config| config.sync_groups.retain(|existing| existing.id != group));
                self.spawn_apply_syncing_to_instances(members.iter().map(|member| member.id).collect());
            },
            MessageToBackend::SetSyncGroupJoinNew { group, value } => {
                // Instances that were following the old choice stay where they are; only instances that have never
                // been assigned (and new ones) follow the new one.
                let groups = self.config.lock().get().sync_groups.clone();
                {
                    let mut instances = self.instance_state.write();
                    for instance in instances.instances.iter_mut() {
                        let configuration = instance.configuration.get();
                        if configuration.sync_group.is_none() && !configuration.disable_file_syncing {
                            let current = crate::syncing::group_for(configuration, &groups).map(|entry| entry.id.clone());
                            instance.configuration.modify(|configuration| match current {
                                Some(id) => configuration.sync_group = Some(id.as_ref().into()),
                                None => configuration.disable_file_syncing = true,
                            });
                        }
                    }
                }
                self.config.lock().modify(|config| {
                    for entry in &mut config.sync_groups {
                        entry.join_new = value && entry.id == group;
                    }
                });
            },
            MessageToBackend::SetInstanceSyncGroup { id, group } => {
                let groups = self.config.lock().get().sync_groups.clone();
                if group.as_ref().is_some_and(|group| !groups.iter().any(|existing| &existing.id == group)) {
                    return;
                }
                {
                    let mut instances = self.instance_state.write();
                    let Some(instance) = instances.instances.get_mut(id) else {
                        return;
                    };
                    if !instance.processes.is_empty() || !instance.closing_processes.is_empty() {
                        self.send.send_warning(format!("Close {} before changing its sync group", instance.name));
                        return;
                    }
                    instance.configuration.modify(|configuration| match &group {
                        Some(group) => {
                            configuration.sync_group = Some(group.as_ref().into());
                            configuration.disable_file_syncing = false;
                        },
                        None => {
                            configuration.sync_group = None;
                            configuration.disable_file_syncing = true;
                        },
                    });
                }
                // Unshares what the old group linked (keeping copies) and links what the new one shares.
                self.spawn_apply_syncing_to_instances(vec![id]);
            },
            MessageToBackend::GetBackendConfiguration { channel } => {
                _ = channel.send(self.config.lock().get().clone());
            },
            MessageToBackend::SetLaunchDefaults { memory, jvm_flags, jvm_binary } => {
                self.config.lock().modify(|backend_config| {
                    backend_config.memory = memory;
                    backend_config.jvm_flags = jvm_flags;
                    backend_config.jvm_binary = jvm_binary;
                });
                self.publish_java_launch_defaults();
            },
            MessageToBackend::CleanupOldLogFiles { instance: id, channel } => {
                let logs = self
                    .instance_state
                    .read()
                    .instances
                    .get(id)
                    .map(|instance| instance.dot_minecraft_path.join("logs"));
                let send = self.send.clone();

                tokio::task::spawn_blocking(move || {
                    let mut deleted = 0usize;

                    if let Some(logs) = logs
                        && let Ok(read_dir) = std::fs::read_dir(logs)
                    {
                        for file in read_dir {
                            let Ok(entry) = file else {
                                continue;
                            };

                            let filename = entry.file_name();
                            let Some(filename) = filename.to_str() else {
                                continue;
                            };

                            if filename.ends_with(".log.gz")
                                && std::fs::remove_file(entry.path()).is_ok()
                            {
                                deleted += 1;
                            }
                        }
                    }

                    send.send_success(format!("Deleted {} files", deleted));
                    _ = channel.send(deleted);
                });
            },
            MessageToBackend::UploadLogFile { path, modal_action } => {
                let client = self.http_client_provider.client();
                tokio::task::spawn(async move {
                    let tracker = modal_action.push_tracker("Reading log file".into());
                    tracker.set_total(4);

                    let tracker_for_read = tracker.clone();
                    let read_result = tokio::task::spawn_blocking(move || -> Result<String, String> {
                        let file = std::fs::File::open(path).map_err(|e| format!("Unable to read file: {e}"))?;
                        let mut reader = std::io::BufReader::new(file);
                        let buffer = reader
                            .fill_buf()
                            .map_err(|e| format!("Error while reading file: {e}"))?;
                        let is_gzip = buffer.len() >= 2 && buffer[0] == 0x1F && buffer[1] == 0x8B;

                        // Keep the start (~1 MB) and end (~10 MB) of oversized logs so crash stack traces at
                        // the tail are preserved while staying under mclo.gs's ~10.5 MB limit.
                        let content = if is_gzip {
                            let gz_decoder = flate2::bufread::GzDecoder::new(reader);
                            read_upload_log_head_tail(gz_decoder, 1_000_000, 9_500_000, 256 * 1024 * 1024)
                        } else {
                            read_upload_log_head_tail(reader, 1_000_000, 9_500_000, 256 * 1024 * 1024)
                        }
                        .map_err(|e| format!("Error while reading file: {e}"))?;

                        tracker_for_read.set_title("Redacting sensitive information".into());
                        tracker_for_read.set_count(1);

                        Ok(log_reader::replace(&content).into_owned())
                    })
                    .await;

                    let replaced = match read_result {
                        Ok(Ok(text)) => text,
                        Ok(Err(error)) => {
                            modal_action.set_finished_with_error(log_reader::replace(&error).into());
                            return;
                        },
                        Err(e) => {
                            modal_action.set_finished_with_error(format!("Error while reading file: {e}").into());
                            return;
                        },
                    };

                    tracker.set_title("Uploading to mclo.gs".into());
                    tracker.set_count(2);

                    if replaced.trim_ascii().is_empty() {
                        modal_action.set_finished_with_error("Log file was empty, didn't upload".into());
                        return;
                    }

                    let result = client.post("https://api.mclo.gs/1/log").form(&[("content", &*replaced)]).send().await;

                    let resp = match result {
                        Ok(resp) => resp,
                        Err(e) => {
                            let error = format!("Error while uploading log: {e:?}");
                            modal_action.set_finished_with_error(error.into());
                            return;
                        },
                    };

                    tracker.set_count(3);

                    let bytes = match resp.bytes().await {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            let error = format!("Error while reading mclo.gs response: {e:?}");
                            modal_action.set_finished_with_error(error.into());
                            return;
                        },
                    };

                    #[derive(Deserialize)]
                    struct McLogsResponse {
                        success: bool,
                        url: Option<String>,
                        error: Option<String>,
                    }

                    let response: McLogsResponse = match serde_json::from_slice(&bytes) {
                        Ok(response) => response,
                        Err(e) => {
                            let error = format!("Error while deserializing mclo.gs response: {e:?}");
                            modal_action.set_finished_with_error(error.into());
                            return;
                        },
                    };

                    if response.success {
                        if let Some(url) = response.url {
                            modal_action.set_visit_url(ModalActionVisitUrl {
                                message: format!("Open {}", url).into(),
                                url: url.into(),
                                prevent_auto_finish: true,
                                auto_open: false,
                            });
                            modal_action.set_finished();
                        } else {
                            modal_action.set_finished_with_error("Success returned, but missing url".into());
                        }
                    } else {
                        if let Some(e) = response.error {
                            let error = format!("mclo.gs rejected upload: {e}");
                            modal_action.set_finished_with_error(error.into());
                        } else {
                            modal_action.set_finished_with_error("Failure returned, but missing error".into());
                        }
                    }

                    tracker.set_count(4);
                    tracker.set_finished(ProgressTrackerFinishType::Normal);
                });
            },
            MessageToBackend::AddNewAccount { modal_action } => {
                let Some(_job) = self.quit_coordinator.start_job() else { return };
                let this = self.clone();
                tokio::spawn(async move {
                    let _job = _job;
                    this.login_flow(&modal_action, None, true).await;
                    modal_action.set_finished();
                });
            },
            MessageToBackend::AddOfflineAccount { name, uuid } => {
                let mut account_info = self.account_info.write();
                if account_info
                    .get()
                    .accounts
                    .get(&uuid)
                    .is_some_and(|existing| !existing.offline)
                {
                    drop(account_info);
                    self.send
                        .send_warning("That UUID already belongs to a Microsoft account. Leave the UUID blank to generate a new offline account.");
                    return;
                }
                account_info.modify(|account_info| {
                    account_info.accounts.insert(uuid, BackendAccount {
                        username: name,
                        offline: true,
                        head: None
                    });
                    account_info.selected_account = Some(uuid);
                });
            },
            MessageToBackend::SelectAccount { uuid } => {
                let mut account_info = self.account_info.write();

                let info = account_info.get();
                if info.selected_account == Some(uuid) || !info.accounts.contains_key(&uuid) {
                    return;
                }

                account_info.modify(|account_info| {
                    account_info.selected_account = Some(uuid);
                });
            },
            MessageToBackend::DeleteAccount { uuid } => {
                {
                    let mut account_info = self.account_info.write();
                    account_info.modify(|account_info| {
                        account_info.accounts.shift_remove(&uuid);
                        if account_info.selected_account == Some(uuid) {
                            account_info.selected_account = account_info.accounts.keys().next().copied();
                        }
                    });
                }
                self.cached_minecraft_profiles.write().remove(&uuid);
                let this = self.clone();
                tokio::spawn(async move {
                    // Serialized with sign-in, so a sign-in finishing meanwhile can't leave credentials behind or have
                    // its freshly saved ones deleted.
                    let _permit = this.login_semaphore.acquire().await;
                    if this.account_info.write().get().accounts.contains_key(&uuid) {
                        return;
                    }
                    if let Some(secret_storage) = this.get_secret_storage(None).await
                        && let Err(error) = secret_storage.delete_credentials(uuid).await
                    {
                        log::warn!("Unable to remove stored credentials for {uuid}: {error}");
                        this.send.send_warning("Unable to remove the account's saved sign-in from Windows Credential Manager");
                    }
                });
            },
            MessageToBackend::ReorderAccounts { from_index, delta } => {
                let mut account_info = self.account_info.write();
                account_info.modify(|account_info| {
                    let to_index = (from_index as isize + delta) as usize;

                    if from_index >= account_info.accounts.len() || to_index >= account_info.accounts.len() || from_index == to_index {
                        return;
                    }

                    account_info.accounts.move_index(from_index, to_index);
                });
            },
            MessageToBackend::SetProxyConfiguration { config } => {
                self.config.lock().modify(|backend_config| {
                    backend_config.proxy = config;
                });

                self.update_http_clients().await;
            },
            MessageToBackend::GameplayControl(control) => {
                self.handle_gameplay_control(control);
            },
            MessageToBackend::SetDiscordRichPresence { config } => {
                self.config.lock().modify(|backend_config| {
                    backend_config.discord_rpc = config;
                });

                self.sync_discord_presence();
            },
            MessageToBackend::SetProxyPassword { password } => {
                match self.secret_storage.get_or_init(PlatformSecretStorage::new).await {
                    Ok(storage) => {
                        if password.is_empty() {
                            if let Err(e) = storage.delete_proxy_password().await {
                                log::warn!("Failed to delete proxy password from keyring: {:?}", e);
                                return;
                            }
                        } else if let Err(e) = storage.write_proxy_password(&password).await {
                            log::warn!("Failed to write proxy password to keyring: {:?}", e);
                            self.send.send_error("Failed to save proxy password to system keyring");
                            return;
                        }
                    },
                    Err(e) => {
                        log::warn!("Failed to initialize secret storage: {:?}", e);
                        self.send.send_error("Failed to access system keyring for proxy password");
                        return;
                    }
                }

                self.update_http_clients().await;
            },
            MessageToBackend::CreateInstanceShortcut { id, path } => {
                let Some(name) = self.instance_state.read().instances.get(id).map(|instance| instance.name) else {
                    return;
                };
                let send = self.send.clone();
                tokio::task::spawn_blocking(move || {
                    let result = std::env::current_exe().and_then(|exe| crate::shortcut::create_shortcut(
                        path, &format!("Launch {name}"), &exe, &["--run-instance", name.as_str()],
                    ));
                    if let Err(err) = result {
                        send.send_error(format!("Could not create the instance shortcut: {err}"));
                    }
                });
            },
            MessageToBackend::RelocateInstance { id, path } => {
                let this = Arc::clone(self);
                tokio::task::spawn(async move {
                    let Ok(_maintenance) = this.maintenance.try_acquire() else {
                        this.send.send_warning("Another maintenance operation is active.");
                        return;
                    };

                    let (instance_root, is_running) = {
                        let instances = this.instance_state.read();
                        let Some(instance) = instances.instances.get(id) else {
                            return;
                        };
                        let running = !instance.processes.is_empty()
                            || !instance.closing_processes.is_empty()
                            || instance.launch_keepalive.as_ref().is_some_and(|k| k.is_alive());
                        (instance.root_path.clone(), running)
                    };

                    if is_running {
                        this.send.send_warning("Close Minecraft before relocating this instance.");
                        return;
                    }

                    let mut is_normal_instance_folder = false;
                    if let Ok(stripped) = path.strip_prefix(&this.directories.instances_dir)
                        && crate::fs::is_single_component_path(stripped)
                    {
                        is_normal_instance_folder = true;
                        let is_real_folder = !instance_root.is_symlink();
                        if is_real_folder && let Some(name) = stripped.to_str() {
                            if let Err(err) = std::fs::remove_dir(&path)
                                && err.kind() != std::io::ErrorKind::NotFound
                            {
                                this.send.send_warning(format!("Cannot relocate instance: {err}"));
                                return;
                            }
                            this.rename_instance(id, name).await;
                            return;
                        }
                    }

                    if cfg!(windows) {
                        let mut instances = this.instance_state.write();
                        if let Some(instance) = instances.instances.get_mut(id) {
                            this.file_watching.write().unwatch_subdirectories_of_instance(id);
                            instance.mark_all_dirty(&this, false);
                        }
                    }

                    let dest_path = path.clone();
                    let move_result = tokio::task::spawn_blocking(move || -> Result<(), String> {
                        if let Err(err) = std::fs::remove_dir(&dest_path)
                            && err.kind() != std::io::ErrorKind::NotFound
                        {
                            return Err(format!("Cannot relocate instance: {err}"));
                        }

                        #[cfg(windows)]
                        if let Ok(target) = junction::get_target(&instance_root) {
                            crate::fs::rename_with_fallback_across_devices(&target, &dest_path).map_err(|err| {
                                log::error!("Unable to move instance files from {target:?} to {dest_path:?}: {err:?}");
                                format!("Unable to move instance files: {err}")
                            })?;

                            _ = junction::delete(&instance_root);

                            if !is_normal_instance_folder {
                                junction::create(&dest_path, &instance_root).map_err(|err| {
                                    log::error!("Error while creating junction to moved instance: {err:?}");
                                    format!("Error while creating junction to moved instance: {err}")
                                })?;
                            }

                            return Ok(());
                        }

                        if let Ok(target) = std::fs::read_link(&instance_root) {
                            crate::fs::rename_with_fallback_across_devices(&target, &dest_path).map_err(|err| {
                                log::error!("Unable to move instance files from {target:?} to {dest_path:?}: {err:?}");
                                format!("Unable to move instance files: {err}")
                            })?;

                            _ = std::fs::remove_file(&instance_root);

                            if !is_normal_instance_folder {
                                #[cfg(unix)]
                                std::os::unix::fs::symlink(&dest_path, &instance_root).map_err(|err| {
                                    log::error!("Error while linking to moved instance: {err:?}");
                                    format!("Error while linking to moved instance: {err}")
                                })?;
                                #[cfg(windows)]
                                std::os::windows::fs::symlink_dir(&dest_path, &instance_root).map_err(|err| {
                                    log::error!("Error while linking to moved instance: {err:?}");
                                    format!("Error while linking to moved instance: {err}")
                                })?;
                                #[cfg(not(any(unix, windows)))]
                                compile_error!("Unsupported platform");
                            }

                            return Ok(());
                        }

                        crate::fs::rename_with_fallback_across_devices(&instance_root, &dest_path).map_err(|err| {
                            log::error!("Unable to move instance files: {err:?}");
                            format!("Unable to move instance files: {err}")
                        })?;

                        if !is_normal_instance_folder {
                            #[cfg(unix)]
                            std::os::unix::fs::symlink(&dest_path, &instance_root).map_err(|err| {
                                log::error!("Error while linking to moved instance: {err:?}");
                                format!("Error while linking to moved instance: {err}")
                            })?;
                            #[cfg(windows)]
                            junction::create(&dest_path, &instance_root).map_err(|err| {
                                log::error!("Error while creating junction to moved instance: {err:?}");
                                format!("Error while creating junction to moved instance: {err}")
                            })?;
                            #[cfg(not(any(unix, windows)))]
                            compile_error!("Unsupported platform");
                        }

                        Ok(())
                    })
                    .await;

                    match move_result {
                        Ok(Ok(())) => {
                            if let Some(instance) = this.instance_state.write().instances.get_mut(id) {
                                instance.mark_all_dirty(&this, false);
                                this.send.send(instance.create_modify_message());
                            }
                        },
                        Ok(Err(err)) => {
                            this.send.send_error(err);
                        },
                        Err(err) => {
                            log::error!("Relocate instance worker panicked: {err:?}");
                            this.send.send_error("Unable to move instance files.");
                        },
                    }
                });
            },
            MessageToBackend::UpdateWindowReady => {
                crate::handoff::window_ready(&self.directories.root_launcher_dir);
            },
            MessageToBackend::ConfigureUpdates { manual, startup } => {
                self.manual_updates.store(manual, Ordering::Release);
                if startup {
                    tokio::spawn(crate::update::startup(self.clone(), manual));
                }
            },
            MessageToBackend::ReleaseNotes { channel, refresh } => {
                let client = self.http_client_provider.client();
                tokio::spawn(async move {
                    send_preview(channel, aurora::news::fetch(&client, refresh)).await;
                });
            },
            MessageToBackend::InstallUpdate { update, modal_action } => {
                tokio::task::spawn(crate::update::install_update(
                    self.http_client_provider.clone(),
                    self.directories.clone(),
                    self.send.clone(),
                    update,
                    modal_action,
                    self.gameplay.clone(),
                ));
            },
            MessageToBackend::CheckForLauncherUpdate { channel } => {
                let client = self.http_client_provider.redirecting();
                tokio::task::spawn(async move {
                    let result = crate::update::check_for_updates_manual(client).await.map_err(Arc::from);
                    _ = channel.send(result);
                });
            },
            MessageToBackend::CreateLauncherShortcut { location, channel } => {
                tokio::task::spawn_blocking(move || {
                    let result = crate::shortcut::create_launcher_shortcut(location)
                        .map(Arc::from)
                        .map_err(Arc::from);
                    _ = channel.send(result);
                });
            },
            MessageToBackend::GetStorageOverview { channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.get_storage_overview());
                });
            },
            MessageToBackend::PruneStorage { options, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.prune_storage(options));
                });
            },
            MessageToBackend::InspectInstanceRecovery { id, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.inspect_instance_recovery(id));
                });
            },
            MessageToBackend::RunInstanceRecovery { id, reset_metadata, clean_corrupt_shared_files, channel } => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || {
                    _ = channel.send(this.run_instance_recovery(id, reset_metadata, clean_corrupt_shared_files));
                });
            },
            MessageToBackend::ImportFromOtherLauncher { launcher, import_job, modal_action } => {
                let Some(_job) = self.quit_coordinator.start_job() else { return };
                crate::launcher_import::import_from_other_launcher(self, launcher, import_job, modal_action).await;
            },
            MessageToBackend::GetAccountSkin { account, result } => {
                let backend = self.clone();
                tokio::task::spawn(async move {
                    let Some(account) = backend.get_minecraft_profile(account).await else {
                        _ = result.send(AccountSkinResult::NeedsLogin);
                        return;
                    };

                    if let Some(skin) = account.active_skin() {
                        SkinManager::frontend_request(&backend, skin.url.clone(), skin.variant, result);
                    } else {
                        _ = result.send(AccountSkinResult::Success { skin: None, variant: SkinVariant::Classic });
                    }
                });
            },
            MessageToBackend::SetAccountSkin { account, skin, variant } => {
                let Some((_, access_token)) = self.noninteractive_login_flow(account).await else {
                    self.send.send_error("Unable to get access token");
                    return;
                };

                let variant_str = match variant {
                    SkinVariant::Slim => "slim",
                    _ => "classic",
                };

                let form = reqwest::multipart::Form::new()
                    .text("variant", variant_str)
                    .part("file", reqwest::multipart::Part::bytes(skin.to_vec())
                        .file_name("file.png")
                        .mime_str("image/png").unwrap());

                let response = self.http_client_provider.client()
                    .post("https://api.minecraftservices.com/minecraft/profile/skins")
                    .multipart(form)
                    .bearer_auth(access_token.secret())
                    .send()
                    .await;

                let response = match response {
                    Ok(response) => response,
                    Err(err) => {
                        log::error!("Error while making skin change request: {:?}", err);
                        self.send.send_error("Error while making skin change request");
                        return;
                    },
                };

                let status = response.status();
                if status != reqwest::StatusCode::OK {
                    #[derive(Deserialize)]
                    struct MojangApiResponse {
                        #[serde(rename = "errorMessage")]
                        error_message: String
                    }
                    if let Ok(response) = response.json::<MojangApiResponse>().await {
                        log::error!("Skin change failed: {}", &response.error_message);
                        self.send.send_error(format!("Skin change failed: {}", &response.error_message));
                    } else {
                        log::error!("Skin change failed with non-200 status code: {}", status);
                        self.send.send_error(format!("Skin change failed with non-200 status code: {}", status));
                    }
                    return;
                } else if let Ok(profile) = response.json().await {
                    self.cached_minecraft_profiles.write().insert(account, CachedMinecraftProfile::new(profile));
                }
            },
            MessageToBackend::GetAccountCapes { account, result } => {
                let backend = self.clone();
                tokio::task::spawn(async move {
                    let Some(account) = backend.get_minecraft_profile(account).await else {
                        _ = result.send(AccountCapesResult::NeedsLogin);
                        return;
                    };

                    _ = result.send(AccountCapesResult::Success {
                        capes: account.capes
                    });
                });
            },
            MessageToBackend::SetAccountCape { account, cape } => {
                let Some((_, access_token)) = self.noninteractive_login_flow(account).await else {
                    self.send.send_error("Unable to get access token");
                    return;
                };

                let request = if let Some(cape) = cape {
                    #[derive(Serialize)]
                    struct PutActiveCape {
                        #[serde(rename = "capeId")]
                        cape_id: Uuid
                    }

                    self.http_client_provider.client().put("https://api.minecraftservices.com/minecraft/profile/capes/active").json(&PutActiveCape {
                        cape_id: cape
                    })
                } else {
                    self.http_client_provider.client().delete("https://api.minecraftservices.com/minecraft/profile/capes/active")
                };

                let response = request
                    .bearer_auth(access_token.secret())
                    .send()
                    .await;

                let response = match response {
                    Ok(response) => response,
                    Err(err) => {
                        log::error!("Error while making cape change request: {:?}", err);
                        self.send.send_error("Error while making cape change request");
                        return;
                    },
                };

                let status = response.status();
                if status != reqwest::StatusCode::OK {
                    #[derive(Deserialize)]
                    struct MojangApiResponse {
                        #[serde(rename = "errorMessage")]
                        error_message: String
                    }
                    if let Ok(response) = response.json::<MojangApiResponse>().await {
                        log::error!("Cape change failed: {}", &response.error_message);
                        self.send.send_error(format!("Cape change failed: {}", &response.error_message));
                    } else {
                        log::error!("Cape change failed with non-200 status code: {}", status);
                        self.send.send_error(format!("Cape change failed with non-200 status code: {}", status));
                    }
                    return;
                } else if let Ok(profile) = response.json().await {
                    self.cached_minecraft_profiles.write().insert(account, CachedMinecraftProfile::new(profile));
                }
            },
            MessageToBackend::RequestSkinLibrary => {
                SkinManager::load_skin_library(&self);
            },
            MessageToBackend::RemoveFromSkinLibrary { skin } => {
                SkinManager::remove_skin(&self, skin);
            },
            MessageToBackend::AddToSkinLibrary { source } => {
                let (bytes, filename) = match source {
                    bridge::message::UrlOrFile::Url { url } => {
                        let url = match url::Url::parse(&*url) {
                            Ok(url) => url,
                            Err(err) => {
                                log::error!("Invalid URL: {}", err);
                                self.send.send_error(format!("Invalid URL: {}", err));
                                return;
                            },
                        };

                        let filename = url.path_segments()
                            .and_then(|s| s.last())
                            .unwrap_or("skin.png")
                            .to_owned();

                        let response = self.http_client_provider.redirecting().get(url).send().await;

                        let response = match response {
                            Ok(response) => response,
                            Err(err) => {
                                log::error!("Error while requesting skin: {:?}", err);
                                self.send.send_error("Error while requesting skin, see logs for more details");
                                return;
                            },
                        };

                        let bytes = match response.bytes().await {
                            Ok(bytes) => bytes.to_vec(),
                            Err(err) => {
                                log::error!("Error while downloading skin: {:?}", err);
                                self.send.send_error("Error while downloading skin, see logs for more details");
                                return;
                            },
                        };

                        (bytes, filename)
                    },
                    bridge::message::UrlOrFile::File { path } => {
                        let bytes = match std::fs::read(&path) {
                            Ok(bytes) => bytes,
                            Err(err) => {
                                log::error!("Error while reading skin file: {:?}", err);
                                self.send.send_error("Error while reading skin file, see logs for more details");
                                return;
                            },
                        };

                        let filename = path.file_name()
                            .map(|s| s.to_string_lossy())
                            .unwrap_or(Cow::Borrowed("skin.png"))
                            .into_owned();

                        (bytes, filename)
                    },
                };

                let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png);
                let image = match image {
                    Ok(image) => image,
                    Err(err) => {
                        if let image::ImageError::Decoding(_) = err {
                            self.send.send_error("Skin is not a valid PNG image");
                        } else {
                            log::error!("An error occurred while loading the image: {:?}", err);
                            self.send.send_error("An error occurred while loading the image, see logs for more details");
                        }
                        return;
                    },
                };
                if !SkinManager::is_valid_size(&image) {
                    self.send.send_error("Invalid skin file. Must be 64x64 or 64x32.");
                    return;
                }

                let filename = sanitize_filename::sanitize_with_options(filename, sanitize_filename::Options { windows: true, ..Default::default() });
                let filename = crate::fs::unique_name(&self.directories.skin_library_dir, &filename, false);
                let path = self.directories.skin_library_dir.join(&*filename);

                if let Err(err) = crate::fs::write_safe(&path, &bytes) {
                    log::error!("Error while saving skin: {:?}", err);
                    self.send.send_error("Error while saving skin, see logs for more details");
                    return;
                }
                SkinManager::skin_added(&self);
            },
            MessageToBackend::CopyPlayerSkin { username } => {
                let lookup_url = format!(
                    "https://api.mojang.com/minecraft/profile/lookup/name/{}",
                    username
                );
                let response = match self.http_client_provider.client().get(&lookup_url).send().await {
                    Ok(r) => r,
                    Err(err) => {
                        log::error!("CopyPlayerSkin: failed to request Mojang API: {:?}", err);
                        self.send.send_error("Failed to request Mojang API");
                        return;
                    }
                };
                if response.status() == reqwest::StatusCode::NOT_FOUND {
                    self.send.send_error(format!("Player '{}' not found", username));
                    return;
                }
                if !response.status().is_success() {
                    log::error!("CopyPlayerSkin: Mojang API returned status {}", response.status());
                    self.send.send_error(format!("Failed to request Mojang API: status {}", response.status()));
                    return;
                }
                let body = match response.text().await {
                    Ok(b) => b,
                    Err(err) => {
                        log::error!("CopyPlayerSkin: failed to read Mojang API response: {:?}", err);
                        self.send.send_error("Failed to read Mojang API response");
                        return;
                    }
                };
                let profile_lookup: serde_json::Value = match serde_json::from_str(&body) {
                    Ok(v) => v,
                    Err(err) => {
                        log::error!("CopyPlayerSkin: failed to deserialize Mojang API response: {:?}", err);
                        self.send.send_error("Failed to deserialize Mojang API response");
                        return;
                    }
                };
                let uuid = match profile_lookup["id"].as_str() {
                    Some(id) => id.to_owned(),
                    None => {
                        log::error!("CopyPlayerSkin: missing 'id' field in Mojang API response");
                        self.send.send_error("Failed to deserialize Mojang API response");
                        return;
                    }
                };

                let session_url = format!(
                    "https://sessionserver.mojang.com/session/minecraft/profile/{}",
                    uuid
                );
                let response = match self.http_client_provider.client().get(&session_url).send().await {
                    Ok(r) => r,
                    Err(err) => {
                        log::error!("CopyPlayerSkin: failed to request session server: {:?}", err);
                        self.send.send_error("Failed to request Mojang session server");
                        return;
                    }
                };
                if !response.status().is_success() {
                    log::error!("CopyPlayerSkin: session server returned status {}", response.status());
                    self.send.send_error(format!("Failed to request Mojang session server: status {}", response.status()));
                    return;
                }
                let body = match response.text().await {
                    Ok(b) => b,
                    Err(err) => {
                        log::error!("CopyPlayerSkin: failed to read session server response: {:?}", err);
                        self.send.send_error("Failed to read Mojang session server response");
                        return;
                    }
                };

                let skin_url = match Self::extract_skin_url_from_profile(&body) {
                    Some(url) => url,
                    None => {
                        self.send.send_error(format!("Player '{}' has no skin", username));
                        return;
                    }
                };

                let url = match url::Url::parse(&*skin_url) {
                    Ok(url) => url,
                    Err(err) => {
                        log::error!("CopyPlayerSkin: failed to parse skin URL: {}", err);
                        self.send.send_error("Failed to parse skin URL");
                        return;
                    }
                };

                let filename = format!("{}.png", username);

                let response = match self.http_client_provider.redirecting().get(url).send().await {
                    Ok(r) => r,
                    Err(err) => {
                        log::error!("CopyPlayerSkin: failed to request skin texture: {:?}", err);
                        self.send.send_error("Error while requesting skin, see logs for more details");
                        return;
                    }
                };
                if !response.status().is_success() {
                    log::error!("CopyPlayerSkin: skin texture request returned status {}", response.status());
                    self.send.send_error(format!("Failed to request skin texture: status {}", response.status()));
                    return;
                }
                let bytes = match response.bytes().await {
                    Ok(bytes) => bytes.to_vec(),
                    Err(err) => {
                        log::error!("CopyPlayerSkin: failed to read skin texture: {:?}", err);
                        self.send.send_error("Error while downloading skin, see logs for more details");
                        return;
                    }
                };

                let image = match image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) {
                    Ok(image) => image,
                    Err(_) => {
                        self.send.send_error("Player skin is not a valid PNG image");
                        return;
                    }
                };
                if !SkinManager::is_valid_size(&image) {
                    self.send.send_error("Player skin has invalid dimensions. Must be 64x64 or 64x32.");
                    return;
                }

                let filename = sanitize_filename::sanitize_with_options(filename, sanitize_filename::Options { windows: true, ..Default::default() });
                let filename = crate::fs::unique_name(&self.directories.skin_library_dir, &filename, false);
                let path = self.directories.skin_library_dir.join(&*filename);

                if let Err(err) = crate::fs::write_safe(&path, &bytes) {
                    log::error!("CopyPlayerSkin: failed to save skin: {:?}", err);
                    self.send.send_error("Error while saving skin, see logs for more details");
                    return;
                }
                SkinManager::skin_added(&self);
            },
            MessageToBackend::Login { account, modal_action } => {
                let Some(_job) = self.quit_coordinator.start_job() else { return };
                let this = self.clone();
                tokio::spawn(async move {
                    let _job = _job;
                    this.login_flow(&modal_action, Some(account), true).await;
                    modal_action.set_finished();
                });
            },
            MessageToBackend::Quit => {
                self.should_quit.store(true, Ordering::Relaxed);
            },
            MessageToBackend::MoveInstanceToGroup { instance_id, group } => {
                if let Some(instance) = self.instance_state.write().instances.get_mut(instance_id) {
                    let group = if group.trim_ascii().is_empty() {
                        None
                    } else {
                        Some(group)
                    };
                    instance.configuration.modify(|cfg| cfg.group = group);
                    self.send.send(instance.create_modify_message());
                }
            }
        }
    }

    /// Asks the instance's game processes to close, killing any that can't be asked; the backend kills processes that
    /// are still closing after their grace period.
    pub(crate) fn kill_instance(&self, id: InstanceID) {
        let mut instance_state = self.instance_state.write();
        let Some(instance) = instance_state.instances.get_mut(id) else {
            self.send.send_error("Can't kill instance, unknown id");
            return;
        };

        if instance.processes.is_empty() && instance.closing_processes.is_empty() {
            self.send.send_error("Can't kill instance, instance wasn't running");
            return;
        }

        for (game, _) in instance.closing_processes.drain(..) {
            let result = game.process.kill();

            if let Err(err) = result {
                self.send.send_error("Failed to kill instance");
                log::error!("Failed to kill instance: {err:?}");
            }
        }

        let now = Instant::now();
        for mut game in instance.processes.drain(..) {
            let mut result = game.process.close();
            if result.is_err() {
                result = game.process.kill();
            } else {
                instance.closing_processes.push((game, now + Duration::from_secs(3)));
            }

            if let Err(err) = result {
                self.send.send_error("Failed to kill instance");
                log::error!("Failed to kill instance: {err:?}");
            }
        }

        instance.update_session();
        self.send.send(instance.create_modify_message());
        self.restore_mods_folder_if_stopped(instance);
        self.sync_gameplay(&mut instance_state);
    }

    pub(crate) async fn start_instance(
        self: &Arc<Self>,
        id: InstanceID,
        quick_play: Option<QuickPlayLaunch>,
        offline: bool,
        live_game_output: Option<tokio::sync::oneshot::Sender<tokio::sync::broadcast::Receiver<GameOutputMsg>>>,
        modal_action: ModalAction,
        benchmark: Option<crate::benchmark::BenchmarkLaunch>,
    ) {
        let Some(Ok(maintenance)) = modal_action.cancellable_download(self.maintenance.acquire()).await else {
            return;
        };
        if modal_action.has_requested_cancel() || self.should_quit.load(Ordering::Acquire) {
            return;
        }
        let keepalive = KeepAlive::new();

        let (instance_name, dot_minecraft, mut configuration) = if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
            if let Some(launch_keepalive) = &instance.launch_keepalive && launch_keepalive.is_alive() {
                modal_action.set_finished_with_error("Can't launch instance, already launching".into());
                return;
            }

            self.quit_coordinator.set_can_quit(false);
            instance.launch_keepalive = Some(keepalive.create_handle());

            self.send.send(MessageToFrontend::MoveInstanceToTop {
                id
            });
            self.send.send(instance.create_modify_message());

            (Arc::<str>::from(instance.name.as_str()), instance.dot_minecraft_path.clone(), instance.configuration.get().clone())
        } else {
            self.send.send_error("Can't launch instance, unknown id");
            modal_action.set_finished_with_error("Can't launch instance, unknown id".into());
            return;
        };

        drop(maintenance);
        crate::launch::apply_global_launch_defaults(&mut configuration, self.config.lock().get());
        if let Some(run) = &benchmark {
            if let Some(preset) = run.config.preset {
                configuration.performance_mode = crate::benchmark::from_preset(preset);
            }
            if let Some(reduced) = run.config.reduce_java_workers {
                configuration.reduce_java_workers = reduced;
            }
        }
        let require_worker_support = benchmark.as_ref().is_some_and(|run| run.require_worker_support);
        let compares_ephemera = benchmark.is_some_and(|run| run.compares_ephemera);
        #[cfg(windows)]
        let direct_launch = !configuration.wrapper_command.as_ref().is_some_and(|wrapper| wrapper.enabled);

        scopeguard::defer! {
            modal_action.set_finished();
            let mut state = self.instance_state.write();
            drop(keepalive);
            if let Some(instance) = state.instances.get_mut(id) {
                if let Some(launch_keepalive) = &instance.launch_keepalive && !launch_keepalive.is_alive() {
                    instance.launch_keepalive = None;
                }
                self.restore_mods_folder_if_stopped(instance);
                self.send.send(instance.create_modify_message());
            }
            self.sync_gameplay(&mut state);
        }

        // Fast-check account presence before pipelining auth with launch preparation so
        // missing-account notices return immediately without mutating mods or fetching metadata.
        let has_selected_account = {
            let mut account_info = self.account_info.write();
            let info = account_info.get();
            configuration
                .preferred_account
                .or(info.selected_account)
                .is_some_and(|uuid| info.accounts.contains_key(&uuid))
        };

        let (login_outcome, prepared_result, launch_tracker) = if !has_selected_account {
            let outcome = self.get_login_info(&modal_action, configuration.preferred_account, offline).await;
            (outcome, None, None)
        } else {
            let launch_tracker = modal_action.push_tracker("Launching".into());
            // Every outcome except a successful sign-in ends the launch, so stop preparation straight away rather than
            // making the user wait for downloads before the sign-in notice appears.
            let preferred_account = configuration.preferred_account;
            let login_future = async {
                let outcome = self.get_login_info(&modal_action, preferred_account, offline).await;
                if !matches!(outcome, crate::LoginOutcome::Authenticated(_)) {
                    modal_action.request_cancel.cancel();
                }
                outcome
            };
            let prepare_future = async {
                let prelaunch_res = tokio::select! {
                    _ = self.prelaunch(id, &modal_action) => Ok(()),
                    _ = modal_action.request_cancel.cancelled() => Err(LaunchError::CancelledByUser),
                };
                if let Err(err) = prelaunch_res {
                    return Err(err);
                }
                if modal_action.get_finished_at().is_some() || modal_action.has_requested_cancel() {
                    return Err(LaunchError::CancelledByUser);
                }
                self.launcher
                    .prepare(
                        &self.http_client_provider,
                        dot_minecraft,
                        configuration,
                        quick_play.clone(),
                        &launch_tracker,
                        &modal_action,
                        require_worker_support,
                        compares_ephemera,
                    )
                    .await
            };
            let (login_outcome, prepared) = futures::future::join(login_future, prepare_future).await;
            (login_outcome, Some(prepared), Some(launch_tracker))
        };

        let login_info = match login_outcome {
            crate::LoginOutcome::Authenticated(login_info) => {
                if offline {
                    self.send.send_info(format!(
                        "Launching {} in offline mode as {}.",
                        instance_name, login_info.username
                    ));
                }
                login_info
            },
            crate::LoginOutcome::OfflineFallbackAvailable { username } => {
                let (message, action) = match &quick_play {
                    Some(QuickPlayLaunch::Realms(_)) => (
                        format!("Could not verify your Microsoft account ({username}). Minecraft Realms requires online sign-in."),
                        Some(bridge::message::PlayReadinessAction::ChooseAccount),
                    ),
                    Some(QuickPlayLaunch::Multiplayer(_)) => (
                        format!("Could not verify your Microsoft account ({username}). You can play offline, though online-mode servers require Microsoft sign-in."),
                        Some(bridge::message::PlayReadinessAction::PlayOffline {
                            id,
                            instance_name: instance_name.clone(),
                            quick_play: quick_play.clone(),
                        }),
                    ),
                    _ => (
                        format!("Could not verify your Microsoft account ({username}). You can still play offline."),
                        Some(bridge::message::PlayReadinessAction::PlayOffline {
                            id,
                            instance_name: instance_name.clone(),
                            quick_play: quick_play.clone(),
                        }),
                    ),
                };
                self.send.send(MessageToFrontend::PlayReadinessNotice(
                    bridge::message::PlayReadinessNotice {
                        title: "Microsoft sign-in failed".into(),
                        message: message.into(),
                        is_blocker: true,
                        action,
                    },
                ));
                modal_action.request_cancel.cancel();
                return;
            },
            crate::LoginOutcome::NoAccount { has_any_accounts } => {
                let (title, message, action) = if has_any_accounts {
                    (
                        "Choose an account",
                        "Select a Minecraft account before playing.",
                        bridge::message::PlayReadinessAction::ChooseAccount,
                    )
                } else {
                    (
                        "Sign in to play",
                        "No Minecraft account is signed in yet. Sign in with Microsoft or add an account.",
                        bridge::message::PlayReadinessAction::SignIn,
                    )
                };
                self.send.send(MessageToFrontend::PlayReadinessNotice(
                    bridge::message::PlayReadinessNotice {
                        title: title.into(),
                        message: message.into(),
                        is_blocker: true,
                        action: Some(action),
                    },
                ));
                modal_action.request_cancel.cancel();
                return;
            },
            crate::LoginOutcome::Cancelled => {
                return;
            },
        };

        if modal_action.get_finished_at().is_some() || modal_action.has_requested_cancel() {
            return;
        }

        let launch_tracker = launch_tracker.unwrap();
        let multiplayer_quick_play = quick_play.as_ref().is_some_and(QuickPlayLaunch::is_multiplayer);
        // Decide before spawning Java so a skipped log needs no pipes, reader threads or UI buffer.
        let live_game_output = live_game_output.filter(|sender| {
            !sender.is_closed() && !self.config.lock().get().competitive.suppress_live_output(multiplayer_quick_play)
        });
        let result = match prepared_result.unwrap() {
            Ok(prepared) => {
                self.launcher
                    .spawn_prepared(prepared, login_info, live_game_output.is_some(), &launch_tracker, &modal_action)
                    .await
            },
            Err(err) => Err(err),
        };

        if matches!(result, Err(LaunchError::CancelledByUser)) {
            return;
        }

        let is_err = result.is_err();
        match result {
            Ok(mut child) => {
                if let Some(live_game_output) = live_game_output {
                    if let Some(stdout) = child.stdout.take() {
                        let receiver = log_reader::start_game_output(stdout, child.stderr.take());
                        _ = live_game_output.send(receiver);
                    }
                }

                // Close handles if unused
                child.stderr.take();
                child.stdin.take();
                child.stdout.take();

                #[cfg(windows)]
                if direct_launch {
                    child.process.mark_direct_game();
                }

                let mut state = self.instance_state.write();
                if let Some(instance) = state.instances.get_mut(id) {
                    instance.processes.push(crate::instance::GameProcess {
                        process: child.process,
                        multiplayer_quick_play,
                    });
                    instance.update_session();
                    self.sync_gameplay(&mut state);
                }
                drop(state);
                self.sync_discord_presence();
            },
            Err(ref err) => {
                log::error!("Failed to launch due to error: {:?}", &err);
                modal_action.set_finished_with_error(format!("{}", &err).into());
            },
        }

        launch_tracker.set_finished(ProgressTrackerFinishType::from_err(is_err));
    }

    async fn setup_quickplay_instance(self: &Arc<Self>, preset: QuickplayPreset, minecraft_version: Ustr, modal_action: &ModalAction) -> Option<InstanceID> {
        let loader = crate::quickplay_presets::loader(preset);

        let name = schema::quickplay::INSTANCE_NAME;
        let (id, mods_folder) = if let Some(existing) = self.instance_state.write().instances.iter_mut().find(|i| i.name == name) {
            existing.configuration.modify(|cfg| {
                cfg.minecraft_version = minecraft_version;
                cfg.loader = loader;
                cfg.sandbox = true;
            });
            let mods_folder = if existing.frozen_mods_folder {
                None
            } else {
                Some(existing.content_state[ContentFolder::Mods].path.clone())
            };
            (existing.id, mods_folder)
        } else {
            let tracker = modal_action.push_tracker("Creating instance".into());
            tracker.add_total(2);

            let path = self.create_instance(name, minecraft_version.as_str(), loader, None)?;

            tracker.add_count(1);

            let instance_id = self.load_instance_from_path(&path, true, false)?;

            let mods_folder = if let Some(instance) = self.instance_state.write().instances.get_mut(instance_id) {
                instance.configuration.modify(|cfg| {
                    cfg.minecraft_version = minecraft_version;
                    cfg.loader = loader;
                    cfg.sandbox = true;
                });
                if instance.frozen_mods_folder {
                    None
                } else {
                    Some(instance.content_state[ContentFolder::Mods].path.clone())
                }
            } else {
                None
            };

            tracker.add_count(1);
            tracker.set_finished(ProgressTrackerFinishType::Normal);

            (instance_id, mods_folder)
        };

        if loader == Loader::Vanilla {
            return Some(id);
        }
        let Some(mods_folder) = mods_folder else {
            return Some(id);
        };

        let files = crate::quickplay_presets::resolve_installs(preset, minecraft_version, self.meta.clone(), modal_action).await;

        _ = std::fs::remove_dir_all(mods_folder);
        let install = ContentInstall {
            target: InstallTarget::Instance(id),
            loader,
            minecraft_version,
            files,
        };

        self.install_content(install, modal_action.clone()).await;

        Some(id)
    }

    fn extract_skin_url_from_profile(profile_json: &str) -> Option<Arc<str>> {
        use base64::Engine;
        let parsed: serde_json::Value = serde_json::from_str(profile_json).ok()?;
        for prop in parsed["properties"].as_array()? {
            if prop["name"].as_str() == Some("textures") {
                let encoded = prop["value"].as_str()?;
                let decoded = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
                let textures: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
                let url = textures["textures"]["SKIN"]["url"].as_str()?;
                return Some(url.into());
            }
        }
        None
    }

    pub async fn get_minecraft_profile(&self, account: Uuid) -> Option<MinecraftProfileResponse> {
        if let Some(cached_profile) = self.cached_minecraft_profiles.read().get(&account) {
            if cached_profile.is_valid(Instant::now()) {
                return Some(cached_profile.profile.clone());
            }
        }

        let try_permit = self.login_semaphore.try_acquire();
        let mut _await_permit = None;
        if matches!(try_permit, Err(TryAcquireError::NoPermits)) {
            _await_permit = Some(self.login_semaphore.acquire().await);

            if let Some(cached_profile) = self.cached_minecraft_profiles.read().get(&account) {
                if cached_profile.is_valid(Instant::now()) {
                    return Some(cached_profile.profile.clone());
                }
            }
        }

        let secret_storage = self.get_secret_storage(None).await?;
        let credentials = secret_storage.read_credentials(account).await.ok().flatten().unwrap_or_default();

        Some(self.noninteractive_login_flow_inner(account, credentials).await?.0)
    }

    pub async fn noninteractive_login_flow(&self, account: Uuid) -> Option<(MinecraftProfileResponse, MinecraftAccessToken)> {
        let _permit = self.login_semaphore.acquire().await;

        let secret_storage = self.get_secret_storage(None).await?;
        let credentials = secret_storage.read_credentials(account).await.ok().flatten().unwrap_or_default();

        if let Some(access_token) = credentials.access_token()
            && let Some(cached_profile) = self.cached_minecraft_profiles.read().get(&account)
            && cached_profile.is_valid(Instant::now())
        {
            return Some((cached_profile.profile.clone(), access_token));
        }

        self.noninteractive_login_flow_inner(account, credentials).await
    }

    pub async fn noninteractive_login_flow_inner(&self, account: Uuid, mut credentials: AccountCredentials) -> Option<(MinecraftProfileResponse, MinecraftAccessToken)> {
        log::info!("Doing non-interactive login flow for {account}");
        let login_result = self.login(&mut credentials, Some(account), None, None).await;

        if let Err(LoginError::NeedsUserInteraction) | Err(LoginError::CancelledByUser) = login_result {
            return None;
        }

        let secret_storage = self.get_secret_storage(None).await?;

        let (profile, access_token) = match login_result {
            Ok(login_result) => login_result,
            Err(ref err) => {
                log::error!("Error logging in: {err}");
                if err.should_clear_stored_credentials() {
                    let _ = secret_storage.delete_credentials(account).await;
                }
                return None;
            },
        };

        // Credentials stored for one account never become another's.
        if profile.id != account {
            log::warn!("Stored credentials for {account} signed in as a different account; ignoring them");
            return None;
        }

        self.cached_minecraft_profiles.write().insert(profile.id, CachedMinecraftProfile::new(profile.clone()));

        self.update_account_info_with_profile(&profile, false);

        if let Err(error) = secret_storage.write_credentials(profile.id, &credentials).await {
            log::warn!("Unable to write credentials to keychain: {error}");
        }

        Some((profile, access_token))
    }

    /// Saves credentials right after Microsoft rotated the refresh credential, so it survives a later failure.
    pub async fn persist_rotated_credentials(&self, account: Uuid, credentials: &AccountCredentials) {
        let Some(secret_storage) = self.get_secret_storage(None).await else {
            return;
        };
        if let Err(error) = secret_storage.write_credentials(account, credentials).await {
            log::warn!("Unable to save the renewed sign-in: {error}");
            self.send.send_warning("Unable to save the renewed sign-in. You might need to sign in again next time");
        }
    }

    pub async fn get_secret_storage(&self, modal_action: Option<&ModalAction>) -> Option<&PlatformSecretStorage> {
        match self.secret_storage.get_or_init(PlatformSecretStorage::new).await {
            Ok(secret_storage) => Some(secret_storage),
            Err(error) => {
                log::error!("Error initializing secret storage: {error}");
                if let Some(modal_action) = modal_action {
                    modal_action.set_finished_with_error(format!("Error initializing secret storage: {error}").into());
                }
                return None;
            }
        }
    }

    /// Signs in to `selected_account`, or adds a new account when it is `None`. With `browser` set (the user asked to
    /// sign in) stored credentials are skipped and Microsoft sign-in always opens in the browser.
    pub async fn login_flow(
        &self,
        modal_action: &ModalAction,
        selected_account: Option<Uuid>,
        browser: bool,
    ) -> Option<(MinecraftProfileResponse, MinecraftAccessToken)> {
        let _permit = self.login_semaphore.acquire().await;

        let mut credentials = if let Some(selected_account) = selected_account
            && !browser
        {
            let secret_storage = self.get_secret_storage(Some(modal_action)).await?;

            match secret_storage.read_credentials(selected_account).await {
                Ok(credentials) => credentials.unwrap_or_default(),
                Err(error) => {
                    log::warn!("Unable to read credentials from keychain: {error}");
                    self.send.send_warning(
                        "Unable to read credentials from keychain. You will need to log in again",
                    );
                    AccountCredentials::default()
                },
            }
        } else {
            AccountCredentials::default()
        };

        if let Some(selected_account) = selected_account
            && let Some(access_token) = credentials.access_token()
            && let Some(cached_profile) = self.cached_minecraft_profiles.read().get(&selected_account)
        {
            let now = Instant::now();
            if now >= cached_profile.not_before && now < cached_profile.not_after {
                return Some((cached_profile.profile.clone(), access_token));
            }
        }

        let login_tracker = modal_action.push_tracker("Logging in".into());

        let before_credentials_json = serde_json::to_vec(&credentials).ok();

        let stored_account = selected_account.filter(|_| !browser);
        let login_result = self.login(&mut credentials, stored_account, Some(&login_tracker), Some(&modal_action)).await;

        if matches!(login_result, Err(LoginError::CancelledByUser)) {
            modal_action.set_finished();
            return None;
        }

        let secret_storage = self.get_secret_storage(Some(modal_action)).await?;

        let (profile, access_token) = match login_result {
            Ok(login_result) => {
                login_tracker.set_finished(ProgressTrackerFinishType::Normal);
                login_result
            },
            Err(ref err) => {
                log::error!("Error logging in: {err}");

                if err.should_clear_stored_credentials()
                    && let Some(selected_account) = selected_account
                {
                    let _ = secret_storage.delete_credentials(selected_account).await;
                }

                login_tracker.set_finished(ProgressTrackerFinishType::Error);
                modal_action.set_finished_with_error(format!("{err}").into());
                return None;
            },
        };

        // Signing in as someone else never replaces the selected account or changes who launches the game.
        if let Some(selected_account) = selected_account
            && profile.id != selected_account
        {
            let selected_name = self
                .account_info
                .write()
                .get()
                .accounts
                .get(&selected_account)
                .map(|account| account.username.clone());
            let message = match selected_name {
                Some(selected_name) => format!(
                    "You signed in as {}, but the selected account is {selected_name}. Sign in with {selected_name}, or add {} as a new account.",
                    profile.name, profile.name
                ),
                None => format!("You signed in as {}, which isn't the selected account.", profile.name),
            };
            modal_action.set_finished_with_error(message.into());
            return None;
        }

        self.cached_minecraft_profiles.write().insert(profile.id, CachedMinecraftProfile::new(profile.clone()));

        self.update_account_info_with_profile(&profile, true);

        let credentials_changed = before_credentials_json
            .as_deref()
            .is_none_or(|before| serde_json::to_vec(&credentials).ok().as_deref() != Some(before));
        if credentials_changed {
            if let Err(error) = secret_storage.write_credentials(profile.id, &credentials).await {
                log::warn!("Unable to write credentials to keychain: {error}");
                self.send.send_warning("Unable to write credentials to keychain. You might need to fully log in again next time");
            }
        }

        Some((profile, access_token))
    }

    pub fn update_account_info_with_profile(&self, profile: &MinecraftProfileResponse, select: bool) {
        let mut account_info = self.account_info.write();

        let info = account_info.get();
        let up_to_date = info.accounts.get(&profile.id).is_some_and(|existing| {
            !existing.offline && existing.username == profile.name
        }) && (!select || info.selected_account == Some(profile.id));

        if up_to_date {
            drop(account_info);
            if let Some(skin) = profile.active_skin().cloned() {
                SkinManager::update_account(self, profile.id, skin.url);
            }
            return;
        }

        account_info.modify(|info| {
            match info.accounts.get_mut(&profile.id) {
                Some(existing) => {
                    existing.username = profile.name.clone();
                    existing.offline = false;
                },
                None => {
                    let account = BackendAccount::new_from_profile(profile);
                    info.accounts.insert(profile.id, account);
                },
            }

            if select {
                info.selected_account = Some(profile.id);
            }
        });

        drop(account_info);
        if let Some(skin) = profile.active_skin().cloned() {
            SkinManager::update_account(self, profile.id, skin.url);
        }
    }

    pub async fn download_all_metadata(&self) {
        let Ok(versions) = self.meta.fetch(MinecraftVersionManifestMetadataItem).await else {
            panic!("Unable to get Minecraft version manifest");
        };

        for link in &versions.versions {
            let Ok(version_info) = self.meta.fetch(MinecraftVersionMetadataItem(link)).await else {
                panic!("Unable to get load version: {:?}", link.id);
            };

            let asset_index = format!("{}", version_info.assets);

            let Ok(_) = self.meta.fetch(AssetsIndexMetadataItem {
                url: version_info.asset_index.url,
                cache: self.directories.assets_index_dir.join(format!("{}.json", &asset_index)).into(),
                hash: version_info.asset_index.sha1,
            }).await else {
                panic!("Can't get assets index {:?}", version_info.asset_index.url);
            };

            if let Some(arguments) = &version_info.arguments {
                for argument in arguments.game.iter() {
                    let value = match argument {
                        LaunchArgument::Single(launch_argument_value) => launch_argument_value,
                        LaunchArgument::Ruled(launch_argument_ruled) => &launch_argument_ruled.value,
                    };
                    match value {
                        LaunchArgumentValue::Single(shared_string) => {
                            check_argument_expansions(shared_string.as_str());
                        },
                        LaunchArgumentValue::Multiple(shared_strings) => {
                            for shared_string in shared_strings.iter() {
                                check_argument_expansions(shared_string.as_str());
                            }
                        },
                    }
                }
            } else if let Some(legacy_arguments) = &version_info.minecraft_arguments {
                for argument in legacy_arguments.split_ascii_whitespace() {
                    check_argument_expansions(argument);
                }
            }
        }

        let Ok(runtimes) = self.meta.fetch(MojangJavaRuntimesMetadataItem).await else {
            panic!("Unable to get java runtimes manifest");
        };

        for (platform_name, platform) in &runtimes.platforms {
            for (jre_component, components) in &platform.components {
                if components.is_empty() {
                    continue;
                }

                let runtime_component_dir = self.directories.runtime_base_dir.join(jre_component).join(platform_name.as_str());
                let _ = std::fs::create_dir_all(&runtime_component_dir);
                let Ok(runtime_component_dir) = runtime_component_dir.canonicalize() else {
                    panic!("Unable to create runtime component dir");
                };

                for runtime_component in components {
                    let Ok(manifest) = self.meta.fetch(MojangJavaRuntimeComponentMetadataItem {
                        url: runtime_component.manifest.url,
                        cache: runtime_component_dir.join("manifest.json").into(),
                        hash: runtime_component.manifest.sha1,
                    }).await else {
                        panic!("Unable to get java runtime component manifest");
                    };

                    let keys: &[Arc<std::path::Path>] = &[
                        std::path::Path::new("bin/java").into(),
                        std::path::Path::new("bin/javaw.exe").into(),
                        std::path::Path::new("jre.bundle/Contents/Home/bin/java").into(),
                        std::path::Path::new("MinecraftJava.exe").into(),
                    ];

                    let mut known_executable_path = false;
                    for key in keys {
                        if manifest.files.contains_key(key) {
                            known_executable_path = true;
                            break;
                        }
                    }

                    if !known_executable_path {
                        panic!("{}/{} doesn't contain known java executable", jre_component, platform_name);
                    }
                }
            }
        }

        println!("Done downloading all metadata");
    }
}

fn check_argument_expansions(argument: &str) {
    let mut dollar_last = false;
    for (i, character) in argument.char_indices() {
        if character == '$' {
            dollar_last = true;
        } else if dollar_last && character == '{' {
            let remaining = &argument[i..];
            if let Some(end) = remaining.find('}') {
                let to_expand = &argument[i+1..i+end];
                if ArgumentExpansionKey::from_str(to_expand).is_none() {
                    panic!("Unsupported argument: {:?}", to_expand);
                }
            }
        } else {
            dollar_last = false;
        }
    }
}

async fn send_log_line(line: &[u8], send: &tokio::sync::mpsc::Sender<Arc<str>>, factory: &mut ArcStrFactory) -> Result<(), tokio::sync::mpsc::error::SendError<Arc<str>>> {
    let text = String::from_utf8_lossy(line);
    let replaced = log_reader::replace(text.trim_ascii_end());
    send.send(factory.create(&replaced)).await
}

/// Reads a single `\n`-terminated line up to `max_bytes`, avoiding OOM on pathological single-line logs.
fn read_bounded_line<R: BufRead>(reader: &mut R, out: &mut Vec<u8>, max_bytes: usize) -> std::io::Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        let newline = memchr::memchr(b'\n', available);
        let take = match newline {
            Some(idx) => (idx + 1).min(max_bytes.saturating_sub(total)),
            None => available.len().min(max_bytes.saturating_sub(total)),
        };
        out.extend_from_slice(&available[..take]);
        reader.consume(take);
        total += take;
        if newline.is_some() || total >= max_bytes {
            return Ok(total);
        }
    }
}

/// Streams a log reader while keeping up to `head_bytes` from the start and `tail_bytes` from the end
/// (with a hard decompressed scan cap of `max_scan_bytes`), so crash stack traces at the end of large
/// logs are preserved without unbounded memory growth.
fn read_upload_log_head_tail(
    mut reader: impl Read,
    head_bytes: usize,
    tail_bytes: usize,
    max_scan_bytes: usize,
) -> std::io::Result<String> {
    let mut head = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    let mut scanned = 0usize;

    // Fill head first.
    while head.len() < head_bytes && scanned < max_scan_bytes {
        let want = (head_bytes - head.len()).min(chunk.len()).min(max_scan_bytes - scanned);
        let n = reader.read(&mut chunk[..want])?;
        if n == 0 {
            return Ok(String::from_utf8_lossy(&head).into_owned());
        }
        head.extend_from_slice(&chunk[..n]);
        scanned += n;
    }

    // Stream remaining bytes into a fixed-size ring buffer so only the last `tail_bytes` stay in RAM.
    let mut tail = Vec::new();
    let mut tail_write_pos = 0usize;
    let mut tail_wrapped = false;
    let mut omitted_bytes = 0usize;
    let mut hit_scan_cap = false;

    while scanned < max_scan_bytes {
        let want = chunk.len().min(max_scan_bytes - scanned);
        let n = reader.read(&mut chunk[..want])?;
        if n == 0 {
            break;
        }
        scanned += n;
        let data = &chunk[..n];

        if tail_bytes == 0 {
            omitted_bytes = omitted_bytes.saturating_add(n);
            continue;
        }

        if !tail_wrapped && tail.len() + n <= tail_bytes {
            tail.extend_from_slice(data);
        } else {
            if !tail_wrapped {
                let overflow = tail.len() + n - tail_bytes;
                omitted_bytes = omitted_bytes.saturating_add(overflow);
                if n >= tail_bytes {
                    tail.clear();
                    tail.extend_from_slice(&data[n - tail_bytes..]);
                    tail_write_pos = 0;
                    tail_wrapped = true;
                } else {
                    let keep = tail_bytes - n;
                    let start = tail.len() - keep;
                    tail.copy_within(start.., 0);
                    tail.truncate(keep);
                    tail.extend_from_slice(data);
                    tail_write_pos = 0;
                    tail_wrapped = true;
                }
            } else {
                omitted_bytes = omitted_bytes.saturating_add(n);
                if n >= tail_bytes {
                    tail.copy_from_slice(&data[n - tail_bytes..]);
                    tail_write_pos = 0;
                } else {
                    let first = (tail_bytes - tail_write_pos).min(n);
                    tail[tail_write_pos..tail_write_pos + first].copy_from_slice(&data[..first]);
                    if first < n {
                        tail[..n - first].copy_from_slice(&data[first..]);
                    }
                    tail_write_pos = (tail_write_pos + n) % tail_bytes;
                }
            }
        }
    }

    if scanned >= max_scan_bytes {
        let mut probe = [0u8; 1];
        if reader.read(&mut probe)? > 0 {
            hit_scan_cap = true;
        }
    }

    if omitted_bytes == 0 && !hit_scan_cap {
        head.extend_from_slice(&tail);
        return Ok(String::from_utf8_lossy(&head).into_owned());
    }

    let ordered_tail = if tail_wrapped && tail_write_pos > 0 {
        let mut ordered = Vec::with_capacity(tail.len());
        ordered.extend_from_slice(&tail[tail_write_pos..]);
        ordered.extend_from_slice(&tail[..tail_write_pos]);
        ordered
    } else {
        tail
    };

    let head_str = String::from_utf8_lossy(&head);
    let tail_str = String::from_utf8_lossy(&ordered_tail);
    let marker = if hit_scan_cap {
        format!("\n\n... [{omitted_bytes}+ bytes omitted by Aurora Launcher before upload] ...\n\n")
    } else {
        format!("\n\n... [{omitted_bytes} bytes omitted by Aurora Launcher before upload] ...\n\n")
    };
    let mut combined = String::with_capacity(head_str.len() + marker.len() + tail_str.len());
    combined.push_str(&head_str);
    combined.push_str(&marker);
    combined.push_str(&tail_str);
    Ok(combined)
}

#[derive(Debug, Clone)]
struct FileRotationIdentity {
    len: u64,
    #[cfg(unix)]
    dev_ino: (u64, u64),
    #[cfg(not(unix))]
    created: Option<SystemTime>,
}

impl FileRotationIdentity {
    fn replaced_by(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.dev_ino != other.dev_ino
        }
        #[cfg(not(unix))]
        {
            self.created.is_some() && other.created.is_some() && self.created != other.created
        }
    }
}

fn file_rotation_identity(meta: std::fs::Metadata) -> FileRotationIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileRotationIdentity {
            len: meta.len(),
            dev_ino: (meta.dev(), meta.ino()),
        }
    }
    #[cfg(not(unix))]
    {
        FileRotationIdentity {
            len: meta.len(),
            created: meta.created().ok(),
        }
    }
}

#[cfg(test)]
mod preview_tests {
    use super::send_preview;
    use aurora::gameplay::{Gameplay, Limits};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn closing_a_preview_drops_its_held_download_before_the_match_ends() {
        let mode = Gameplay::default();
        mode.set_limits(Limits {
            pause_new_downloads: true,
            ..Default::default()
        });
        let (sender, receiver) = oneshot::channel::<()>();
        let mut preview = std::pin::pin!(send_preview(sender, async {
            let _request = mode.begin_download().await;
            panic!("dismissed review reached the network");
        }));
        assert!(futures::poll!(&mut preview).is_pending());
        drop(receiver);
        assert!(futures::poll!(&mut preview).is_ready());
        mode.set_limits(Limits::default());
        let (sender, receiver) = oneshot::channel();
        send_preview(sender, async { 42 }).await;
        assert_eq!(receiver.await.unwrap(), 42);
    }
}

#[cfg(test)]
mod log_upload_tests {
    use super::*;

    #[test]
    fn small_log_is_returned_verbatim_with_lossy_utf8() {
        let input = b"hello\n\xffworld\n";
        let out = read_upload_log_head_tail(&input[..], 100, 100, 1000).unwrap();
        assert_eq!(out, "hello\n\u{FFFD}world\n");
    }

    #[test]
    fn oversized_log_preserves_head_and_tail_with_omission_marker() {
        let mut input = Vec::new();
        input.extend_from_slice(b"HEAD-START");
        input.extend(std::iter::repeat_n(b'x', 50));
        input.extend_from_slice(b"TAIL-CRASH");
        let out = read_upload_log_head_tail(&input[..], 10, 10, 1000).unwrap();
        assert!(out.starts_with("HEAD-START"));
        assert!(out.ends_with("TAIL-CRASH"));
        assert!(out.contains("50 bytes omitted"));
    }
}
