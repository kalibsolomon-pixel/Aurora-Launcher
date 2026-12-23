use std::{
    borrow::Cow, cmp::Ordering, collections::{BTreeSet, HashMap, HashSet}, ffi::{OsStr, OsString}, fs::File, io::Write, path::{Path, PathBuf}, process::Stdio, sync::{Arc, OnceLock}
};

use aurora::performance::GcTuning;
use bridge::{
    message::QuickPlayLaunch,
    modal_action::{ModalAction, ProgressTracker, ProgressTrackerFinishType},
    safe_path::SafePath,
};
#[cfg(windows)]
use command::PandoraArg;
use command::{PandoraChild, PandoraCommand, PandoraSandbox};
use futures::{FutureExt, StreamExt, TryFutureExt};
use parking_lot::Mutex;
use rand::seq::SliceRandom;
use rayon::prelude::*;
use rc_zip_sync::{ArchiveHandle, ReadZip, rc_zip::EntryKind};
use regex::Regex;
use rustc_hash::{FxHashMap, FxHashSet};
use schema::{
    assets_index::AssetsIndex, fabric_launch::FabricLaunch, forge::{ForgeInstallProfile, ForgeInstallProfileLegacy, ForgeSide}, instance::{AUTO_LIBRARY_PATH_GLFW, AUTO_LIBRARY_PATH_OPENAL, InstanceConfiguration, InstanceWrapperCommandConfiguration, PerformanceMode}, java_runtime_component::{JavaRuntimeComponentFile, JavaRuntimeComponentManifest}, loader::Loader, maven::MavenCoordinate, version::{
        GameLibrary, GameLibraryArtifact, GameLibraryDownloads, GameLibraryExtractOptions, GameLogging, LaunchArgument, LaunchArgumentValue, MinecraftVersion, OsArch, OsName, PartialMinecraftVersion, Rule, RuleAction
    }, version_manifest::MinecraftVersionManifest
};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use ustr::Ustr;

use crate::{
    account::MinecraftLoginInfo, directories::LauncherDirectories, launch_wrapper, metadata::{items::{AssetsIndexMetadataItem, FabricLaunchMetadataItem, FabricLoaderManifestMetadataItem, ForgeInstallerMavenMetadataItem, MinecraftVersionManifestMetadataItem, MinecraftVersionMetadataItem, MojangJavaRuntimeComponentMetadataItem, MojangJavaRuntimesMetadataItem, NeoforgeInstallerMavenMetadataItem}, manager::{
        MetaLoadError, MetadataManager,
    }}
};

mod defaults;
pub use defaults::apply_global_launch_defaults;

#[cfg(target_os = "linux")]
mod linux_gpu;

#[derive(Clone)]
pub struct Launcher {
    gameplay: Arc<aurora::gameplay::Gameplay>,
    meta: Arc<MetadataManager>,
    directories: Arc<LauncherDirectories>,
    launch_wrapper: Arc<Path>,
}

#[derive(thiserror::Error, Debug)]
pub enum LaunchError {
    #[error("Failed to deserialize data:\n{0}")]
    SerdeJsonError(#[from] serde_json::Error),
    #[error("Failed to perform I/O operation:\n{0}")]
    IoError(#[from] std::io::Error),
    #[error("Failed to load java runtime:\n{0}")]
    LoadJavaRuntimeError(#[from] LoadJavaRuntimeError),
    #[error("Failed to load game assets:\n{0}")]
    LoadAssetObjectsError(#[from] LoadAssetObjectsError),
    #[error("Failed to load game libraries:\n{0}")]
    LoadLibrariesError(#[from] LoadLibrariesError),
    #[error("Failed to load metadata:\n{0}")]
    MetaLoadError(#[from] MetaLoadError),
    #[error("Failed read zip:\n{0}")]
    ZipError(#[from] rc_zip_sync::rc_zip::Error),
    #[error("Missing file in zip: {0}")]
    MissingFileInZipError(Cow<'static, str>),
    #[error("Failed to find version: {0}")]
    CantFindVersion(&'static str),
    #[error("Can't find {loader:?} version for Minecraft {minecraft}")]
    CantFindLoader {
        loader: Loader,
        minecraft: &'static str
    },
    #[error("Invalid instance name: {0}")]
    InvalidInstanceName(&'static str),
    #[error("Error running forge post processor")]
    ForgePostProcessorError,
    #[error("Cancelled by user")]
    CancelledByUser,
    #[error(
        "Comparing Java workers requires Java 17 or newer and at least six logical CPUs. Check for custom thread counts or options files in Aurora and your Java environment."
    )]
    WorkerComparisonUnavailable,
    #[error("Loader supports the wrong version of Minecraft: {0}")]
    MismatchedLoaderVersions(Arc<str>),
}

#[derive(PartialEq, Eq)]
pub enum AddVanillaJar {
    Yes,
    No,
}

pub struct PreparedLaunch {
    version_info: Arc<MinecraftVersion>,
    java_path: PathBuf,
    natives_dir: PathBuf,
    dot_minecraft_path: Arc<Path>,
    instance_info: InstanceConfiguration,
    assets_index_name: String,
    classpath: Vec<PathBuf>,
    log_configuration: Option<OsString>,
    performance_java_major: Option<u32>,
    gc_tuning: Option<GcTuning>,
    rule_context: LaunchRuleContext,
}

impl Launcher {
    pub fn new(
        meta: Arc<MetadataManager>,
        directories: Arc<LauncherDirectories>,
        gameplay: Arc<aurora::gameplay::Gameplay>,
    ) -> Self {
        let launch_wrapper = launch_wrapper::create_wrapper(&directories.temp_dir).into();
        Self {
            gameplay,
            meta,
            directories,
            launch_wrapper,
        }
    }

    /// Prepares version metadata, Java runtime, assets, libraries, native extraction, and JVM
    /// performance flags without requiring `MinecraftLoginInfo`, allowing callers to overlap
    /// authentication and mod setup concurrently.
    pub async fn prepare(
        &self,
        http_client: &crate::HttpClientProvider,
        dot_minecraft_path: Arc<Path>,
        mut instance_info: InstanceConfiguration,
        quick_play: Option<QuickPlayLaunch>,
        launch_tracker: &ProgressTracker,
        modal_action: &ModalAction,
        require_worker_support: bool,
        compares_ephemera: bool,
    ) -> Result<PreparedLaunch, LaunchError> {
        log::info!("Preparing launch for {:?}", dot_minecraft_path);

        launch_tracker.set_total(6);

        log::debug!("Creating launch version");

        let (version_info, add_vanilla_jar, preloaded_java_path) = tokio::select! {
            result = self.create_launch_version(http_client, modal_action, launch_tracker, &instance_info) => result?,
            _ = modal_action.request_cancel.cancelled() => {
                return Err(LaunchError::CancelledByUser);
            }
        };

        launch_tracker.add_count(1);

        let _ = std::fs::create_dir_all(&dot_minecraft_path);

        let launch_rule_context = LaunchRuleContext {
            is_demo_user: false,
            custom_resolution: instance_info.window.and_then(|window| window.size()),
            quick_play,
        };

        let mut artifacts = Vec::new();
        let mut natives_to_extract = HashMap::new();
        launch_rule_context.collect_libraries(&version_info.libraries, &mut artifacts, &mut natives_to_extract);

        // Compute natives path based on combined hash of all libraries
        let mut natives_dirname = calculate_natives_dirname(&artifacts);
        if instance_info.sandbox {
            natives_dirname.push_str("-sandbox");
        }
        let natives_dir = self.directories.temp_natives_base_dir.join(natives_dirname);
        let _ = std::fs::create_dir_all(&natives_dir);

        if add_vanilla_jar == AddVanillaJar::Yes {
            let client_download = &version_info.downloads.client;
            artifacts.push(GameLibraryArtifact {
                path: format!("net/minecraft/{0}/minecraft-client-{0}.jar", instance_info.minecraft_version).into(),
                sha1: Some(client_download.sha1),
                size: Some(client_download.size),
                url: client_download.url,
            });
        }

        let tuned_configuration = instance_info.clone();
        let mods_dir = dot_minecraft_path.join("mods");
        let gc_tuning = tokio::task::spawn_blocking(move || {
            gc_tuning(&tuned_configuration, || {
                compares_ephemera
                    || aurora::conflicts::is_product_active(
                        &aurora::conflicts::scan_mods_dir(&mods_dir),
                        aurora::Product::Ephemera,
                    )
            })
        })
        .await
        .unwrap_or_default();

        let mojang_java_binary_future = async {
            let java_path = if let Some(java_path) = preloaded_java_path {
                launch_tracker.add_count(1);
                java_path
            } else {
                self.load_mojang_java_binary(
                    &self.meta,
                    http_client,
                    &instance_info,
                    &version_info,
                    modal_action,
                    launch_tracker,
                )
                .await?
            };
            // Probe as soon as Java is ready, while assets and libraries are still loading.
            let check_workers = instance_info.reduce_java_workers || require_worker_support;
            let major = if gc_tuning.is_some() || check_workers {
                let launch_wrapper = self.launch_wrapper.clone();
                let binary = java_path.clone();
                tokio::task::spawn_blocking(move || java_major_version(&launch_wrapper, &binary))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            let reduce_workers = check_workers
                && worker_policy(
                    &instance_info,
                    require_worker_support,
                    major,
                    std::thread::available_parallelism().map_or(0, |count| count.get()),
                    aurora::performance::inherited_worker_options(),
                )?;
            Ok::<_, LaunchError>((java_path, major, reduce_workers))
        };
        let load_assets_future =
            self.load_assets(&self.meta, http_client, &dot_minecraft_path, &version_info, modal_action, launch_tracker);
        let load_libraries_future =
            self.load_libraries(http_client, &artifacts, modal_action, launch_tracker);
        let load_log_configuration = self.load_log_configuration(http_client, version_info.logging.as_ref(), modal_action);

        log::debug!("Loading java, assets, libraries and log configuration");

        let joined = futures::future::try_join4(
            mojang_java_binary_future,
            load_assets_future.map_err(LaunchError::from),
            load_libraries_future.map_err(LaunchError::from),
            load_log_configuration.map(Ok),
        );

        let (runtime, assets_index_name, library_paths, log_configuration) = tokio::select! {
            result = joined => result?,
            _ = modal_action.request_cancel.cancelled() => {
                return Err(LaunchError::CancelledByUser);
            }
        };

        let (java_path, performance_java_major, reduce_workers) = runtime;
        instance_info.reduce_java_workers = reduce_workers;
        launch_tracker.add_count(1);
        crate::verify_cache::flush_if_dirty_background(&self.gameplay);

        let mut classpath = Vec::with_capacity(library_paths.len());
        let mut native_jars = Vec::new();
        for (raw_path, library_path) in library_paths {
            if let Some(extract_options) = natives_to_extract.get(&raw_path) {
                native_jars.push((library_path, extract_options.clone()));
            } else {
                classpath.push(library_path);
            }
        }

        if !native_jars.is_empty() {
            let natives_dir_for_extract = natives_dir.clone();
            let extracted_marker = natives_dir_for_extract.join(".aurora_extracted");
            if !extracted_marker.is_file() {
                let _ = self.gameplay.run_file_work(move |_| {
                    // Only a complete extraction may be marked, otherwise a transient failure would be reused.
                    let mut complete = true;
                    for (library_path, extract_options) in native_jars {
                        let Ok(file) = std::fs::File::open(library_path) else {
                            complete = false;
                            continue;
                        };
                        let Ok(archive) = file.read_zip() else {
                            complete = false;
                            continue;
                        };
                        for file in archive.entries() {
                            let Some(path) = SafePath::new(&file.name) else {
                                continue;
                            };

                            if let Some(exclude) = &extract_options.exclude {
                                let mut skip = false;
                                for to_exclude in exclude.iter() {
                                    if path.starts_with(to_exclude) {
                                        skip = true;
                                        break;
                                    }
                                }
                                if skip {
                                    continue;
                                }
                            }

                            let output_path = path.to_path(&natives_dir_for_extract);
                            match file.kind() {
                                rc_zip_sync::rc_zip::EntryKind::Directory => {
                                    let _ = std::fs::create_dir_all(output_path);
                                },
                                rc_zip_sync::rc_zip::EntryKind::File => {
                                    if let Some(parent) = output_path.parent() {
                                        let _ = std::fs::create_dir_all(parent);
                                    }
                                    let Ok(mut outfile) = std::fs::File::create(&output_path) else {
                                        complete = false;
                                        continue;
                                    };
                                    if std::io::copy(&mut file.reader(), &mut outfile).is_err() {
                                        complete = false;
                                    }
                                },
                                rc_zip_sync::rc_zip::EntryKind::Symlink => {},
                            }
                        }
                    }
                    if complete {
                        let _ = std::fs::write(&extracted_marker, b"1");
                    }
                })
                .await;
            }
        }

        Ok(PreparedLaunch {
            version_info,
            java_path,
            natives_dir,
            dot_minecraft_path,
            instance_info,
            assets_index_name,
            classpath,
            log_configuration,
            performance_java_major,
            gc_tuning,
            rule_context: launch_rule_context,
        })
    }

    pub async fn spawn_prepared(
        &self,
        prepared: PreparedLaunch,
        login_info: MinecraftLoginInfo,
        read_game_output: bool,
        launch_tracker: &ProgressTracker,
        modal_action: &ModalAction,
    ) -> Result<PandoraChild, LaunchError> {
        let launch_context = LaunchContext {
            launch_wrapper_path: self.launch_wrapper.clone(),
            java_path: prepared.java_path,
            natives_dir: prepared.natives_dir,
            libraries_dir: self.directories.libraries_dir.clone(),
            synced_dir: self.directories.synced_dir.clone(),
            game_dir: prepared.dot_minecraft_path,
            log_configs_dir: self.directories.log_configs_dir.clone(),
            sandbox_dir: self.directories.sandbox_dir.clone(),
            configuration: prepared.instance_info,
            assets_root: self.directories.assets_root_dir.clone(),
            assets_index_name: prepared.assets_index_name,
            classpath: prepared.classpath,
            log_configuration: prepared.log_configuration,
            performance_java_major: prepared.performance_java_major,
            gc_tuning: prepared.gc_tuning,
            rule_context: prepared.rule_context,
            login_info,
        };

        if modal_action.has_requested_cancel() {
            return Err(LaunchError::CancelledByUser);
        }

        log::info!("Launching game process");
        let child = launch_context.launch(&prepared.version_info, read_game_output).await?;

        launch_tracker.add_count(1);

        Ok(child)
    }

    pub async fn launch(
        &self,
        http_client: &crate::HttpClientProvider,
        dot_minecraft_path: Arc<Path>,
        instance_info: InstanceConfiguration,
        quick_play: Option<QuickPlayLaunch>,
        login_info: MinecraftLoginInfo,
        read_game_output: bool,
        launch_tracker: &ProgressTracker,
        modal_action: &ModalAction,
    ) -> Result<PandoraChild, LaunchError> {
        let prepared = self
            .prepare(
                http_client,
                dot_minecraft_path,
                instance_info,
                quick_play,
                launch_tracker,
                modal_action,
                false,
                false,
            )
            .await?;
        self.spawn_prepared(prepared, login_info, read_game_output, launch_tracker, modal_action).await
    }

    async fn create_launch_version(
        &self,
        http_client: &crate::HttpClientProvider,
        modal_action: &ModalAction,
        launch_tracker: &ProgressTracker,
        instance_info: &InstanceConfiguration,
    ) -> Result<(Arc<MinecraftVersion>, AddVanillaJar, Option<PathBuf>), LaunchError> {
        match instance_info.loader {
            Loader::Vanilla => {
                launch_tracker.add_total(1);

                let versions = self.meta.fetch(MinecraftVersionManifestMetadataItem).await?;

                launch_tracker.add_count(1);

                let Some(version) = versions.versions.iter().find(|v| v.id == instance_info.minecraft_version) else {
                    return Err(LaunchError::CantFindVersion(instance_info.minecraft_version.as_str()));
                };

                Ok((self.meta.fetch(MinecraftVersionMetadataItem(version)).await?, AddVanillaJar::Yes, None))
            },
            Loader::Fabric => {
                launch_tracker.add_total(4);

                let fabric_launch = {
                    let launch_tracker = launch_tracker.clone();
                    let meta = Arc::clone(&self.meta);
                    let minecraft_version = instance_info.minecraft_version;

                    async move {
                        let loader_version = if let Some(preferred_version) = instance_info.preferred_loader_version {
                            Ok(preferred_version)
                        } else {
                            let manifest = self.meta.fetch(FabricLoaderManifestMetadataItem).map_err(LaunchError::from).await?;

                            let mut latest_loader_version = manifest.0.iter().find(|v| v.stable);
                            if latest_loader_version.is_none() {
                                latest_loader_version = manifest.0.first();
                            }
                            if let Some(latest_loader_version) = latest_loader_version {
                                Ok(latest_loader_version.version)
                            } else {
                                Err(LaunchError::CantFindLoader { loader: Loader::Fabric, minecraft: instance_info.minecraft_version.as_str() })
                            }
                        }?;

                        launch_tracker.add_count(1);

                        let value = meta.fetch(FabricLaunchMetadataItem {
                            minecraft_version,
                            loader_version,
                        }).await?;

                        launch_tracker.add_count(1);

                        Ok(value)
                    }
                };

                let version_future = {
                    let launch_tracker = launch_tracker.clone();
                    let meta = Arc::clone(&self.meta);
                    let minecraft_version = instance_info.minecraft_version;

                    async move {
                        let versions = meta.fetch(MinecraftVersionManifestMetadataItem).await.map_err(LaunchError::from)?;

                        launch_tracker.add_count(1);

                        let Some(version) = versions.versions.iter().find(|v| v.id == minecraft_version) else {
                            return Err(LaunchError::CantFindVersion(minecraft_version.as_str()));
                        };

                        let value = meta.fetch(MinecraftVersionMetadataItem(version)).await?;

                        launch_tracker.add_count(1);

                        Ok(value)
                    }
                };

                let (version, fabric_launch): (Arc<MinecraftVersion>, Arc<FabricLaunch>) =
                    futures::future::try_join(version_future, fabric_launch).await?;

                let mut version: MinecraftVersion = (*version).clone();

                if let Some(loader) = &fabric_launch.loader {
                    let loader_coordinate = MavenCoordinate::create(&loader.maven);
                    let artifact_path = loader_coordinate.artifact_path();
                    version.libraries.push(GameLibrary {
                        downloads: GameLibraryDownloads {
                            artifact: Some(GameLibraryArtifact {
                                url: format!("https://maven.fabricmc.net/{}", &artifact_path).into(),
                                path: artifact_path.into(),
                                sha1: None,
                                size: None,
                            }),
                            classifiers: None,
                        },
                        name: loader.maven,
                        rules: None,
                        natives: None,
                        extract: None,
                    });
                }

                if let Some(intermediary) = &fabric_launch.intermediary {
                    let intermediary_coordinate = MavenCoordinate::create(&intermediary.maven);
                    let artifact_path = intermediary_coordinate.artifact_path();
                    version.libraries.push(GameLibrary {
                        downloads: GameLibraryDownloads {
                            artifact: Some(GameLibraryArtifact {
                                url: format!("https://maven.fabricmc.net/{}", &artifact_path).into(),
                                path: artifact_path.into(),
                                sha1: None,
                                size: None,
                            }),
                            classifiers: None,
                        },
                        name: intermediary.maven,
                        rules: None,
                        natives: None,
                        extract: None,
                    });
                }

                let libraries = &fabric_launch.launcher_meta.libraries;
                for library in libraries.common.iter().chain(libraries.client.iter()) {
                    let library_coordinate = MavenCoordinate::create(&library.name);
                    let artifact_path = library_coordinate.artifact_path();
                    version.libraries.push(GameLibrary {
                        downloads: GameLibraryDownloads {
                            artifact: Some(GameLibraryArtifact {
                                url: format!("{}{}", &library.url, &artifact_path).into(),
                                path: artifact_path.into(),
                                sha1: Some(library.sha1),
                                size: Some(library.size),
                            }),
                            classifiers: None,
                        },
                        name: library.name,
                        rules: None,
                        natives: None,
                        extract: None,
                    });
                }

                version.main_class = fabric_launch.launcher_meta.main_class.client;

                Ok((Arc::new(version), AddVanillaJar::Yes, None))
            },
            Loader::Forge => {
                launch_tracker.add_total(7);

                // Download Minecraft manifest and neoforge installer maven
                let (minecraft_versions, manifest) = futures::future::try_join(
                    self.meta.fetch(MinecraftVersionManifestMetadataItem),
                    self.meta.fetch(ForgeInstallerMavenMetadataItem)
                ).await?;

                let Some(loader_version) = instance_info.determine_forge_loader_version(&manifest) else {
                    return Err(LaunchError::CantFindLoader {
                        loader: Loader::Forge,
                        minecraft: instance_info.minecraft_version.as_str()
                    });
                };

                self.create_forgelike_launch_version(http_client, modal_action, launch_tracker, instance_info,
                    minecraft_versions,
                    loader_version,
                    "https://maven.minecraftforge.net/net/minecraftforge/forge/{0}/forge-{0}-installer.jar.sha1",
                    "net/minecraftforge/forge/{0}/forge-{0}-installer.jar",
                    "https://maven.minecraftforge.net/net/minecraftforge/forge/{0}/forge-{0}-installer.jar",
                    true,
                ).await
            },
            Loader::NeoForge => {
                launch_tracker.add_total(7);

                // Download Minecraft manifest and neoforge installer maven
                let (minecraft_versions, manifest) = futures::future::try_join(
                    self.meta.fetch(MinecraftVersionManifestMetadataItem),
                    self.meta.fetch(NeoforgeInstallerMavenMetadataItem)
                ).await?;

                let Some(loader_version) = instance_info.determine_neoforge_loader_version(&manifest) else {
                    return Err(LaunchError::CantFindLoader {
                        loader: Loader::NeoForge,
                        minecraft: instance_info.minecraft_version.as_str()
                    });
                };

                self.create_forgelike_launch_version(http_client, modal_action, launch_tracker, instance_info,
                    minecraft_versions,
                    loader_version,
                    "https://maven.neoforged.net/releases/net/neoforged/neoforge/{0}/neoforge-{0}-installer.jar.sha1",
                    "net/neoforged/neoforge/{0}/neoforge-{0}-installer.jar",
                    "https://maven.neoforged.net/releases/net/neoforged/neoforge/{0}/neoforge-{0}-installer.jar",
                    false,
                ).await
            },
        }
    }

    async fn create_forgelike_launch_version(
        &self,
        http_client: &crate::HttpClientProvider,
        modal_action: &ModalAction,
        launch_tracker: &ProgressTracker,
        instance_info: &InstanceConfiguration,
        minecraft_versions: Arc<MinecraftVersionManifest>,
        loader_version: Ustr,
        installer_hash_url: &'static str,
        installer_path: &'static str,
        installer_url: &'static str,
        check_mirrors: bool,
    ) -> Result<(Arc<MinecraftVersion>, AddVanillaJar, Option<PathBuf>), LaunchError> {
        launch_tracker.add_count(1);

        let Some(version_link) = minecraft_versions.versions.iter().find(|v| v.id == instance_info.minecraft_version) else {
            return Err(LaunchError::CantFindVersion(instance_info.minecraft_version.as_str()));
        };

        // Download base Minecraft version and neoforge installer hash
        let installer_hash_url = installer_hash_url.replace("{0}", &loader_version);
        let (base_version, installer_sha1) = futures::future::join(
            self.meta.fetch(MinecraftVersionMetadataItem(version_link)),
            Self::download_sha1(http_client, &installer_hash_url)
        ).await;
        let base_version = base_version?;

        launch_tracker.add_count(1);

        // Download installer jar as an artifact
        let artifacts = &[
            GameLibraryArtifact {
                path: installer_path.replace("{0}", &loader_version).into(),
                sha1: installer_sha1,
                size: None,
                url: installer_url.replace("{0}", &loader_version).into(),
            },
            GameLibraryArtifact {
                path: format!("net/minecraft/{0}/minecraft-client-{0}.jar", instance_info.minecraft_version).into(),
                sha1: Some(base_version.downloads.client.sha1),
                size: Some(base_version.downloads.client.size),
                url: base_version.downloads.client.url,
            },
        ];

        let mojang_java_binary_future = self.load_mojang_java_binary(
            &self.meta,
            http_client,
            instance_info,
            &base_version,
            modal_action,
            launch_tracker,
        );
        let load_installer_library_future = self.load_libraries(http_client, artifacts, modal_action, launch_tracker);

        let (artifact_load_result, java_load_result) = futures::future::try_join(
            load_installer_library_future.map_err(LaunchError::from),
            mojang_java_binary_future.map_err(LaunchError::from),
        ).await?;
        let installer_path = &artifact_load_result[0].1;
        let minecraft_jar_path = &artifact_load_result[1].1;

        let installer_file = std::fs::File::open(installer_path)?;

        let installer_zip = installer_file.read_zip()?;

        // Read install profile
        let Some(install_profile_file) = installer_zip.by_name("install_profile.json") else {
            return Err(LaunchError::MissingFileInZipError(Cow::Borrowed("install_profile.json")));
        };

        let install_profile_bytes = install_profile_file.bytes()?;

        let install_profile = serde_json::from_slice(&install_profile_bytes);

        if install_profile.is_err() {
            if let Ok(install_profile_legacy) = serde_json::from_slice(&install_profile_bytes) {
                launch_tracker.add_count(1);
                let (ver, add_vanilla) = self.create_forgelike_install_version_legacy(install_profile_legacy, installer_zip,
                    base_version, http_client, modal_action, launch_tracker, instance_info, check_mirrors).await?;
                return Ok((ver, add_vanilla, Some(java_load_result)));
            }
        }

        let (ver, add_vanilla) = self.create_forgelike_install_version_modern(install_profile?, installer_zip,
            installer_path, minecraft_jar_path, &java_load_result, base_version, http_client,
            modal_action, launch_tracker, instance_info, check_mirrors).await?;
        Ok((ver, add_vanilla, Some(java_load_result)))
    }

    async fn create_forgelike_install_version_modern(
        &self,
        install_profile: ForgeInstallProfile,
        installer_zip: ArchiveHandle<'_, File>,
        installer_path: &PathBuf,
        minecraft_jar_path: &PathBuf,
        java_path: &PathBuf,
        base_version: Arc<MinecraftVersion>,
        http_client: &crate::HttpClientProvider,
        modal_action: &ModalAction,
        launch_tracker: &ProgressTracker,
        instance_info: &InstanceConfiguration,
        check_mirrors: bool,
    ) -> Result<(Arc<MinecraftVersion>, AddVanillaJar), LaunchError> {
        if &*install_profile.minecraft != instance_info.minecraft_version.as_str() {
            return Err(LaunchError::MismatchedLoaderVersions(install_profile.minecraft.clone()));
        }

        // Read partial minecraft version
        let mut version_file_name = &*install_profile.json;
        if version_file_name.starts_with('/') {
            version_file_name = &version_file_name[1..];
        }
        let Some(version_file) = installer_zip.by_name(&version_file_name) else {
            return Err(LaunchError::MissingFileInZipError(Cow::Owned(version_file_name.to_string())));
        };
        let version: PartialMinecraftVersion = serde_json::from_slice(&version_file.bytes()?)?;

        // Extract files in maven/ into libraries, used in 1.16 and below
        for entry in installer_zip.entries() {
            if entry.kind() != EntryKind::File {
                continue;
            }

            if let Some(path) = entry.name.strip_prefix("maven/") {
                let Some(safe) = SafePath::new(path) else {
                    continue;
                };
                let path_in_library = safe.to_path(&self.directories.libraries_dir);
                if path_in_library.metadata().is_ok_and(|meta| meta.len() == entry.uncompressed_size) {
                    continue;
                }
                let Ok(bytes) = entry.bytes() else {
                    continue;
                };

                if let Some(parent) = path_in_library.parent() {
                    _ = std::fs::create_dir_all(parent);
                }

                _ = crate::fs::write_atomic(&path_in_library, &bytes);
            }
        }

        // Download mirror list
        let mirror = if check_mirrors && let Some(mirror_list) = &install_profile.mirror_list {
            Self::download_random_mirror(http_client, mirror_list).await
        } else {
            None
        };

        launch_tracker.add_count(1);

        // Download libraries
        let libraries = install_profile.libraries.iter().filter_map(|library| {
            let mut artifact = library.downloads.artifact.clone()?;
            if let Some(builtin) = installer_zip.by_name(format!("maven/{}", artifact.path)) {
                if !path_is_normal(artifact.path.as_str()) {
                    log::warn!("Refusing to install artifact with illegal path: {}", artifact.path);
                    return None;
                }

                let path = self.directories.libraries_dir.join(artifact.path);

                if let Some(sha1) = &artifact.sha1 {
                    let mut expected_hash = [0u8; 20];
                    if hex::decode_to_slice(sha1.as_str(), &mut expected_hash).is_ok() {
                        if crate::verify_cache::check_verified_sha1(&path, expected_hash, artifact.size.map(u64::from)) {
                            return None;
                        }
                    };
                }

                if let Ok(bytes) = builtin.bytes() {
                    _ = crate::fs::write_atomic(&path, &bytes);
                } else {
                    log::warn!("Unable to copy {} from zip", artifact.path);
                }
            }
            if artifact.url.is_empty() {
                return None;
            }
            if let Some(mirror) = &mirror {
                if artifact.url.starts_with("http") && !artifact.url.starts_with("https://libraries.minecraft.net/") && artifact.url.ends_with(artifact.path.as_str()) {
                    artifact.url = format!("{}{}", mirror, artifact.path).into();
                }
            }
            Some(artifact)
        }).collect::<Vec<_>>();

        self.load_libraries(http_client, &libraries, modal_action, launch_tracker).await?;

        let forge_temp = self.directories.temp_dir.join("forge_installer");

        let mut data = FxHashMap::default();

        for (key, sided_data) in install_profile.data {
            let value = sided_data.client;
            if value.is_empty() {
                continue;
            }

            if value.starts_with('[') && value.ends_with(']') {
                let artifact = MavenCoordinate::create(&value[1..value.len()-1]);
                let artifact_path = artifact.artifact_path();
                if let Some(target) = SafePath::new(&artifact_path) {
                    let target = target.to_path(&self.directories.libraries_dir);
                    data.insert(key, target.into_os_string());
                } else {
                    log::error!("Artifact generated invalid path: {}", artifact_path);
                }
            } else if value.starts_with('\'') && value.ends_with('\'') {
                data.insert(key, OsString::from(&value[1..value.len()-1]));
            } else {
                let mut file_name = &*value;
                if file_name.starts_with('/') {
                    file_name = &file_name[1..];
                }
                let Some(file) = installer_zip.by_name(&file_name) else {
                    return Err(LaunchError::MissingFileInZipError(Cow::Owned(file_name.to_string())));
                };
                if let Some(target) = SafePath::new(file_name) {
                    let target = target.to_path(&forge_temp);
                    if !target.metadata().is_ok_and(|meta| meta.len() == file.uncompressed_size) {
                        crate::fs::write_atomic(&target, &file.bytes()?)?;
                    }
                    data.insert(key, target.into_os_string());
                } else {
                    log::error!("Unable to extract {}", file_name);
                }
            }
        }

        drop(installer_zip);

        data.insert("SIDE".into(), "client".into());
        data.insert("MINECRAFT_JAR".into(), minecraft_jar_path.as_os_str().to_os_string());
        data.insert("MINECRAFT_VERSION".into(), OsString::from(&*install_profile.minecraft));
        // ROOT is omitted
        data.insert("INSTALLER".into(), installer_path.as_os_str().to_os_string());
        data.insert("LIBRARY_DIR".into(), self.directories.libraries_dir.as_os_str().to_os_string());

        let processor_tracker = modal_action.push_tracker("Forge Post Processors".into());
        processor_tracker.set_total(install_profile.processors.len());

        for processor in install_profile.processors.iter() {
            if let Some(sides) = &processor.sides {
                if !sides.iter().any(|side| *side == ForgeSide::Client) {
                    processor_tracker.add_count(1);

                    continue;
                }
            }

            let jar = MavenCoordinate::create(&processor.jar);

            // Check if the output already exists and the step can be skipped
            let skip = self.can_skip_forge_processor(&jar, processor, &data);
            if skip {
                processor_tracker.add_count(1);
                continue;
            }

            let relative_jar_path = jar.artifact_path();

            let Some(safe_jar_path) = SafePath::new(&relative_jar_path) else {
                log::error!("Unable to run processor, invalid path: {}", relative_jar_path);
                processor_tracker.add_count(1);
                continue;
            };

            let jar_path = safe_jar_path.to_path(&self.directories.libraries_dir);
            let jar_file = std::fs::File::open(&jar_path)?;
            let jar_zip = jar_file.read_zip()?;

            let Some(manifest_file) = jar_zip.by_name("META-INF/MANIFEST.MF") else {
                return Err(LaunchError::MissingFileInZipError(Cow::Borrowed("META-INF/MANIFEST.MF")));
            };

            let manifest_bytes = manifest_file.bytes()?;

            drop(jar_zip);
            drop(jar_file);

            let Ok(manifest_str) = str::from_utf8(&manifest_bytes) else {
                log::error!("Unable to run processor, MANIFEST.MF is not utf8 encoded");
                processor_tracker.add_count(1);
                continue;
            };

            let manifest_map = crate::java_manifest::parse_java_manifest(manifest_str);

            let Some(main_class) = manifest_map.get("Main-Class") else {
                log::error!("Unable to run processor, can't find Main-Class in MANIFEST.MF");
                processor_tracker.add_count(1);
                continue;
            };

            let mut command = std::process::Command::new(java_path);

            command.current_dir(&forge_temp);
            command.stdin(Stdio::inherit());
            command.stdout(Stdio::inherit());
            command.stderr(Stdio::inherit());

            command.arg("-cp");
            let processor_cp = join_paths_lossy(
                processor
                    .classpath
                    .iter()
                    .map(|f| {
                        let artifact = MavenCoordinate::create(&**f);
                        self.directories.libraries_dir.join(artifact.artifact_path())
                    })
                    .chain(std::iter::once(jar_path)),
            );
            command.arg(processor_cp);

            command.arg(main_class);

            for arg in processor.args.iter() {
                let expanded = if arg.starts_with('[') && arg.ends_with(']') {
                    let artifact = MavenCoordinate::create(&arg[1..arg.len()-1]);
                    let artifact_path = artifact.artifact_path();
                    if let Some(target) = SafePath::new(&artifact_path) {
                        let target = target.to_path(&self.directories.libraries_dir);
                        Cow::Owned(target.into_os_string())
                    } else {
                        log::error!("Artifact generated invalid path: {}", artifact_path);
                        continue;
                    }
                } else if &**arg == "{ROOT}/libraries/" {
                    Cow::Borrowed(self.directories.libraries_dir.as_os_str())
                } else {
                    expand_forge_argument(&arg, &data)
                };
                command.arg(expanded);
            }

            let exit_code = tokio::task::spawn_blocking(move || -> std::io::Result<std::process::ExitStatus> {
                let mut child = command.spawn()?;
                child.wait()
            })
            .await
            .map_err(std::io::Error::other)??;

            if !exit_code.success() {
                return Err(LaunchError::ForgePostProcessorError);
            }

            processor_tracker.add_count(1);
        }

        processor_tracker.set_finished(ProgressTrackerFinishType::Normal);

        launch_tracker.add_count(1);

        let add_vanilla_jar = if install_profile.processors.is_empty() {
            AddVanillaJar::Yes
        } else {
            AddVanillaJar::No
        };

        Ok((Arc::new(version.apply_to(&base_version)), add_vanilla_jar))
    }

    async fn create_forgelike_install_version_legacy(
        &self,
        install_profile: ForgeInstallProfileLegacy,
        installer_zip: ArchiveHandle<'_, File>,
        base_version: Arc<MinecraftVersion>,
        http_client: &crate::HttpClientProvider,
        modal_action: &ModalAction,
        launch_tracker: &ProgressTracker,
        instance_info: &InstanceConfiguration,
        check_mirrors: bool,
    ) -> Result<(Arc<MinecraftVersion>, AddVanillaJar), LaunchError> {
        if &*install_profile.install.minecraft != instance_info.minecraft_version.as_str() {
            return Err(LaunchError::MismatchedLoaderVersions(install_profile.install.minecraft.clone()));
        }

        // Extract forge jar
        let Some(file) = installer_zip.by_name(&install_profile.install.file_path) else {
            return Err(LaunchError::MissingFileInZipError(Cow::Owned(install_profile.install.file_path.to_string())));
        };
        let forge_path = MavenCoordinate::create(&install_profile.install.path).artifact_path();
        if !path_is_normal(forge_path.as_str()) {
            return Err(LoadLibrariesError::IllegalLibraryPath(forge_path.into()).into());
        }
        let forge_artifact_path = self.directories.libraries_dir.join(forge_path.as_str());
        crate::fs::write_safe(&forge_artifact_path, &file.bytes()?)?;

        // Read partial minecraft version
        let version: PartialMinecraftVersion = install_profile.version_info.into_partial_version(ForgeSide::Client);

        // Download mirror list
        let mirror = if check_mirrors {
            Self::download_random_mirror(http_client, &install_profile.install.mirror_list).await
        } else {
            None
        };

        launch_tracker.add_count(1);

        // Download libraries with mirror
        if let Some(libraries) = &version.libraries {
            let libraries = libraries.iter().filter_map(|library| {
                let mut artifact = library.downloads.artifact.clone()?;
                if let Some(mirror) = &mirror {
                    if artifact.url.starts_with("http") && !artifact.url.starts_with("https://libraries.minecraft.net/") && artifact.url.ends_with(artifact.path.as_str()) {
                        artifact.url = format!("{}{}", mirror, artifact.path).into();
                    }
                }
                Some(artifact)
            }).collect::<Vec<_>>();

            self.load_libraries(http_client, &libraries, modal_action, launch_tracker).await?;
        }

        Ok((Arc::new(version.apply_to(&base_version)), AddVanillaJar::Yes))
    }

    async fn download_sha1(http_client: &crate::HttpClientProvider, url: &str) -> Option<Ustr> {
        let response = http_client.redirecting()
            .get(url)
            .send().await.ok()?;

        let bytes = response.bytes().await.ok()?;

        if bytes.len() != 40 {
            return None;
        }

        Some(str::from_utf8(&bytes).ok()?.into())
    }

    async fn download_random_mirror(http_client: &crate::HttpClientProvider, url: &str) -> Option<Arc<str>> {
        let response = http_client.redirecting()
            .get(url)
            .send().await.ok()?;

        let bytes = response.bytes().await.ok()?;

        #[derive(Deserialize)]
        struct Mirror {
            url: Arc<str>,
        }

        let mirrors: Vec<Mirror> = serde_json::from_slice(&bytes).ok()?;

        let mirror = mirrors.choose(&mut rand::thread_rng())?;

        Some(mirror.url.clone())
    }

    async fn load_mojang_java_binary(
        &self,
        meta: &MetadataManager,
        http_client: &crate::HttpClientProvider,
        configuration: &InstanceConfiguration,
        version_info: &MinecraftVersion,
        modal_action: &ModalAction,
        launch_tracker: &ProgressTracker,
    ) -> Result<PathBuf, LoadJavaRuntimeError> {
        if let Some(jvm_binary) = &configuration.jvm_binary {
            if jvm_binary.enabled && let Some(path) = &jvm_binary.path {
                if let Some(binary) = Self::search_for_java_binary(&path) {
                    return Ok(binary);
                }
            }
        }

        if let Some(force_external_java) = std::env::var_os("FORCE_EXTERNAL_JAVA") {
            let paths = std::env::split_paths(&force_external_java);

            let mut found_versions = BTreeSet::new();

            let needed_version = if let Some(java_version) = &version_info.java_version {
                java_version.major_version
            } else {
                8
            };

            for path in paths {
                let Some(binary) = Self::search_for_java_binary(&path) else {
                    continue;
                };

                let Some(major_version) = self.get_major_java_version(&binary) else {
                    continue;
                };

                if major_version == needed_version {
                    return Ok(binary);
                } else {
                    found_versions.insert(major_version);
                }
            }

            return Err(LoadJavaRuntimeError::UnableToFindExternalBinary(needed_version, found_versions.into_iter().collect()));
        }

        let mut platform: Ustr = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => "linux".into(),
            ("linux", "x86") => "linux-i386".into(),
            ("macos", "x86_64") => "mac-os".into(),
            ("macos", "aarch64") => "mac-os-arm64".into(),
            ("windows", "aarch64") => "windows-arm64".into(),
            ("windows", "x86_64") => "windows-x64".into(),
            ("windows", "x86") => "windows-x86".into(),
            ("macos", b) => format!("mac-os-{b}").into(),
            (a, b) => format!("{a}-{b}").into(),
        };

        let jre_component = if let Some(java_version) = &version_info.java_version {
            java_version.component
        } else {
            "jre-legacy".into()
        };

        let runtimes = meta.fetch(MojangJavaRuntimesMetadataItem).await?;

        let mut runtime_platform = runtimes.platforms.get(&platform).ok_or(LoadJavaRuntimeError::UnknownPlatform)?;
        let mut runtime_components = runtime_platform.components.get(&jre_component);

        // Fall back to x86 runtime on mac-os, since Rosetta exists
        let missing_runtime_component = runtime_components.map(Vec::is_empty).unwrap_or(true);
        if missing_runtime_component && platform == "mac-os-arm64" {
            platform = "mac-os".into();
            runtime_platform = runtimes.platforms.get(&platform).ok_or(LoadJavaRuntimeError::UnknownPlatform)?;
            runtime_components = runtime_platform.components.get(&jre_component);
        }

        let Some(runtime_components) = runtime_components else {
            return Err(LoadJavaRuntimeError::UnknownComponentForPlatform);
        };
        let runtime_component = runtime_components.first().ok_or(LoadJavaRuntimeError::UnknownComponentForPlatform)?;

        if !crate::fs::is_single_component_path_str(jre_component.as_str()) {
            return Err(LoadJavaRuntimeError::InvalidComponentPath);
        }
        if !crate::fs::is_single_component_path_str(&platform) {
            return Err(LoadJavaRuntimeError::InvalidComponentPath);
        }

        let runtime_component_dir = self.directories.runtime_base_dir.join(jre_component).join(platform);
        let fresh_install = !runtime_component_dir.exists();
        let _ = std::fs::create_dir_all(&runtime_component_dir);
        let Ok(runtime_component_dir) = runtime_component_dir.canonicalize() else {
            return Err(LoadJavaRuntimeError::InvalidComponentPath);
        };

        let runtime = meta.fetch(MojangJavaRuntimeComponentMetadataItem {
            url: runtime_component.manifest.url,
            cache: runtime_component_dir.join("manifest.json").into(),
            hash: runtime_component.manifest.sha1,
        }).await?;

        let initial_title = if fresh_install {
            "Downloading Java Runtime"
        } else {
            "Verifying integrity of Java Runtime"
        };

        let java_runtime_tracker = modal_action.push_download_tracker(initial_title.into());

        let result = do_java_runtime_load(
            http_client,
            &self.gameplay,
            runtime_component_dir,
            fresh_install,
            runtime,
            &java_runtime_tracker,
        )
        .await;

        java_runtime_tracker.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));

        launch_tracker.add_count(1);

        result
    }

    async fn load_assets(
        &self,
        meta: &MetadataManager,
        http_client: &crate::HttpClientProvider,
        game_dir: &Arc<Path>,
        version_info: &MinecraftVersion,
        modal_action: &ModalAction,
        launch_tracker: &ProgressTracker,
    ) -> Result<String, LoadAssetObjectsError> {
        let asset_index = format!("{}", version_info.assets);

        let assets_index = meta.fetch(AssetsIndexMetadataItem {
            url: version_info.asset_index.url,
            cache: self.directories.assets_index_dir.join(format!("{}.json", &asset_index)).into(),
            hash: version_info.asset_index.sha1,
        }).await?;

        let initial_title = Arc::from("Verifying integrity of game assets");
        let assets_tracker = modal_action.push_download_tracker(initial_title);

        let assets_dir = if assets_index.map_to_resources == Some(true) {
            game_dir.join("resources").into()
        } else if assets_index.r#virtual == Some(true) {
            self.directories.assets_root_dir.join("virtual").join("legacy").into()
        } else {
            self.directories.assets_objects_dir.clone()
        };

        let result =
            do_asset_objects_load(http_client, &self.gameplay, assets_index, assets_dir, &assets_tracker).await;

        assets_tracker.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));

        launch_tracker.add_count(1);

        result?;

        Ok(asset_index)
    }

    async fn load_libraries(
        &self,
        http_client: &crate::HttpClientProvider,
        artifacts: &[GameLibraryArtifact],
        modal_action: &ModalAction,
        launch_tracker: &ProgressTracker,
    ) -> Result<Vec<(Ustr, PathBuf)>, LoadLibrariesError> {
        let initial_title = Arc::from("Verifying integrity of game libraries");
        let libraries_tracker = modal_action.push_download_tracker(initial_title);

        let result = do_libraries_load(
            http_client,
            &self.gameplay,
            artifacts,
            self.directories.libraries_dir.clone(),
            &libraries_tracker,
        )
        .await;

        libraries_tracker.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));

        launch_tracker.add_count(1);

        result
    }

    async fn load_log_configuration(
        &self,
        http_client: &crate::HttpClientProvider,
        logging: Option<&GameLogging>,
        modal_action: &ModalAction,
    ) -> Option<OsString> {
        let Some(logging) = logging else {
            return None;
        };
        let Some(client) = &logging.client else {
            return None;
        };
        let id = client.file.id.as_str();
        if !path_is_normal(id) {
            log::error!("Log configuration has invalid path: {}", id);
            return None;
        }
        let path = self.directories.log_configs_dir.join(id);

        let _ = std::fs::create_dir(&self.directories.log_configs_dir);

        let mut expected_hash = [0u8; 20];
        let Ok(_) = hex::decode_to_slice(client.file.sha1.as_str(), &mut expected_hash) else {
            log::error!("Log configuration has invalid sha1: {}", client.file.sha1.as_str());
            return None;
        };

        let valid_hash_on_disk = {
            let path = path.clone();
            let expected_size = Some(client.file.size as u64);
            self.gameplay.run_file_work(move |_| {
                crate::verify_cache::check_verified_sha1(&path, expected_hash, expected_size)
            }).await.unwrap()
        };

        if valid_hash_on_disk {
            return Some(expand_logging_argument(client.argument.as_str(), &path));
        }

        let tracker = modal_action.push_download_tracker("Downloading log configuration".into());
        let result = download_bytes_with_retry(http_client, client.file.url.as_str(), &self.gameplay).await;
        tracker.set_finished(ProgressTrackerFinishType::Fast);
        let Ok(bytes) = result else {
            log::error!("Failed to download log configuration");
            return None;
        };

        if bytes.len() != client.file.size as usize {
            log::error!("Rejecting log configuration because invalid size");
            return None;
        }

        let actual_hash = Sha1::digest(&bytes);
        if expected_hash != *actual_hash {
            log::error!("Log configuration has incorrect hash");
            return None;
        }

        let write_path = path.clone();
        let written = self.gameplay.run_file_work(move |_| {
            let res = std::fs::write(&write_path, &bytes);
            if res.is_ok() {
                crate::verify_cache::record_verified_sha1(&write_path, expected_hash);
            }
            res
        })
        .await
        .ok()
        .and_then(Result::ok);

        if written.is_none() {
            log::error!("Failed to write log configuration to disk");
            return None;
        }

        Some(expand_logging_argument(client.argument.as_str(), &path))
    }

    fn can_skip_forge_processor(&self, jar: &MavenCoordinate<'_>, processor: &schema::forge::ForgeInstallProcessor, data: &FxHashMap<String, OsString>) -> bool {
        if let Some(outputs) = &processor.outputs {
            if outputs.is_empty() {
                return false;
            }
            for (key, value) in outputs {
                let key = expand_forge_argument(key, data);
                let value = expand_forge_argument(value, data);

                let Some(value) = value.to_str() else {
                    return false;
                };

                let mut expected_hash = [0u8; 20];
                let Ok(_) = hex::decode_to_slice(value, &mut expected_hash) else {
                    return false;
                };

                if !crate::verify_cache::check_verified_sha1(Path::new(&key), expected_hash, None) {
                    return false;
                }
            }
            true
        } else {
            let mut argmap = FxHashMap::default();

            let mut last_key = None;
            for arg in processor.args.iter() {
                if arg.starts_with("--") {
                    last_key = Some(arg.as_str());
                } else if let Some(key) = last_key.take() {
                    argmap.insert(key, arg.as_str());
                }
            }

            match jar.artifact_id {
                "installertools" => {
                    match argmap.get("--task") {
                        Some(&"PROCESS_MINECRAFT_JAR") => {
                            if argmap.get("--output") == Some(&"{PATCHED}") {
                                if let Some(path) = data.get("PATCHED") {
                                    return Path::new(path).exists();
                                }
                            }
                        },
                        Some(&"MCP_DATA") => {
                            if argmap.get("--output") == Some(&"{MAPPINGS}") {
                                if let Some(path) = data.get("MAPPINGS") {
                                    return Path::new(path).exists();
                                }
                            }
                        },
                        Some(&"DOWNLOAD_MOJMAPS") => {
                            if argmap.get("--output") == Some(&"{MOJMAPS}") {
                                if let Some(path) = data.get("MOJMAPS") {
                                    return Path::new(path).exists();
                                }
                            }
                        },
                        Some(&"MERGE_MAPPING") => {
                            if argmap.get("--output") == Some(&"{MERGED_MAPPINGS}") {
                                if let Some(path) = data.get("MERGED_MAPPINGS") {
                                    return Path::new(path).exists();
                                }
                            }
                        },
                        _ => {}
                    }
                },
                "jarsplitter" => {
                    if argmap.get("--input") != Some(&"{MINECRAFT_JAR}") {
                        return false;
                    }
                    if argmap.get("--slim") != Some(&"{MC_SLIM}") {
                        return false;
                    }
                    if argmap.get("--extra") != Some(&"{MC_EXTRA}") {
                        return false;
                    }
                    let Some(slim_path) = data.get("MC_SLIM") else {
                        return false;
                    };
                    let Some(extra_path) = data.get("MC_EXTRA") else {
                        return false;
                    };
                    return Path::new(slim_path).exists() && Path::new(extra_path).exists();
                },
                "AutoRenamingTool" => {
                    if argmap.get("--input") != Some(&"{MC_SLIM}") {
                        return false;
                    }
                    if argmap.get("--output") != Some(&"{MC_SRG}") {
                        return false;
                    }
                    if let Some(path) = data.get("MC_SRG") {
                        return Path::new(path).exists();
                    }
                },
                "binarypatcher" => {
                    if argmap.get("--clean") != Some(&"{MC_SRG}") {
                        return false;
                    }
                    if argmap.get("--output") != Some(&"{PATCHED}") {
                        return false;
                    }
                    if let Some(path) = data.get("PATCHED") {
                        return Path::new(path).exists();
                    }
                },
                _ => {}
            }
            false
        }
    }

    fn search_for_java_binary(path: &Path) -> Option<PathBuf> {
        if path.is_file() {
            return Some(path.to_path_buf());
        }

        let paths: &[&'static str] = if std::env::consts::OS == "linux" {
            &["bin", "java"]
        } else if std::env::consts::OS == "macos" {
            &["jre.bundle", "Contents", "Home", "bin", "java"]
        } else if std::env::consts::OS == "windows" {
            &["bin", "javaw.exe"]
        } else {
            return None;
        };

        for start in (0..paths.len()).rev() {
            let mut new_path = path.to_path_buf();
            for fragment_index in start..paths.len() {
                let fragment = paths[fragment_index];
                new_path.push(fragment);
                if fragment_index == paths.len()-1 {
                    if new_path.is_file() {
                        return Some(new_path);
                    } else {
                        break;
                    }
                } else if !new_path.is_dir() {
                    break;
                }
            }
        }

        None
    }

    fn get_major_java_version(&self, binary: &Path) -> Option<u32> {
        java_major_version(&self.launch_wrapper, binary)
    }
}

/// Parses `JAVA_VERSION="21.0.7"` or `JAVA_VERSION="1.8.0_402"` from a JDK/JRE's `release` file.
fn parse_java_release_major(content: &str) -> Option<u32> {
    for line in content.lines() {
        let Some(rest) = line.strip_prefix("JAVA_VERSION=") else {
            continue;
        };
        let trimmed = rest.trim().trim_matches('"').trim_matches('\'');
        let version = trimmed.strip_prefix("1.").unwrap_or(trimmed);
        let major_str = version.split(['.', '_', '-', '+']).next()?;
        if let Ok(major) = major_str.parse::<u32>() && (6..=99).contains(&major) {
            return Some(major);
        }
    }
    None
}

/// Fast-path reading `<java_home>/release` next to `bin/java` so we don't spawn a JVM subprocess on every launch.
fn java_major_from_release_file(binary: &Path) -> Option<u32> {
    let bin_dir = binary.parent()?;
    let java_home = bin_dir.parent()?;
    let release_path = java_home.join("release");
    let content = std::fs::read_to_string(release_path).ok()?;
    parse_java_release_major(&content)
}

/// Asks a Java binary for its major version, checking `<java_home>/release` and an in-memory
/// stat cache before falling back to spawning the launch wrapper subprocess.
fn java_major_version(launch_wrapper: &Path, binary: &Path) -> Option<u32> {
    if let Some(major) = java_major_from_release_file(binary) {
        return Some(major);
    }

    static CACHE: OnceLock<Mutex<FxHashMap<(PathBuf, u64, u64), u32>>> = OnceLock::new();
    let stat_key = std::fs::metadata(binary).ok().and_then(|meta| {
        let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some((binary.to_path_buf(), meta.len(), mtime))
    });
    if let Some(key) = &stat_key
        && let Some(&cached) = CACHE.get_or_init(Default::default).lock().get(key)
    {
        return Some(cached);
    }

    let mut command = std::process::Command::new(binary);
    command.arg("-jar");
    command.arg(launch_wrapper.as_os_str().to_os_string());
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped());

    let mut process = command.spawn().ok()?;

    let mut stdin = process.stdin.take()?;
    stdin.write_all(b"printproperty\njava.specification.version\nexit\n").ok()?;
    stdin.flush().ok()?;

    let output = process.wait_with_output().ok()?;

    if !output.status.success() {
        return None;
    }

    let output = output.stdout.trim_ascii();
    let mut output = str::from_utf8(output).ok()?;
    if output.starts_with("1.") {
        output = &output[2..];
    }
    let major = output.parse().ok()?;
    if let Some(key) = stat_key {
        CACHE.get_or_init(Default::default).lock().insert(key, major);
    }
    Some(major)
}

fn write_and_record_verified(path: &Path, bytes: &[u8], expected_hash: [u8; 20]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    if let Ok(meta) = file.metadata() {
        crate::verify_cache::record_verified_sha1_from_meta(path, &meta, expected_hash);
    }
    Ok(())
}

async fn download_launch_artifact(
    clients: &dyn aurora::gameplay::DownloadClient,
    url: &str,
    expected_size: Option<u64>,
    gameplay: &aurora::gameplay::Gameplay,
    on_progress: Option<&(dyn Fn(usize) + Send + Sync)>,
) -> Result<bytes::Bytes, aurora::download::StreamDownloadError> {
    let options = aurora::download::DownloadOptions {
        expected_size,
        on_progress,
        ..Default::default()
    };
    aurora::download::download_bytes(clients, url, options, gameplay).await
}

async fn download_bytes_with_retry(
    clients: &dyn aurora::gameplay::DownloadClient,
    url: &str,
    gameplay: &aurora::gameplay::Gameplay,
) -> Result<bytes::Bytes, aurora::download::StreamDownloadError> {
    download_launch_artifact(clients, url, None, gameplay, None).await
}

fn expand_logging_argument(argument: &str, path: &Path) -> OsString {
    let mut dollar_last = false;
    let mut builder = OsString::new();
    let mut copied_to_builder = 0;
    for (i, character) in argument.char_indices() {
        if character == '$' {
            dollar_last = true;
        } else if dollar_last && character == '{' {
            let remaining = &argument[i..];
            if let Some(end) = remaining.find('}') {
                let to_expand = &argument[i+1..i+end];
                if to_expand == "path" {
                    builder.push(&argument[copied_to_builder..i-1]);
                    builder.push(path.as_os_str());
                    copied_to_builder = i+end+1;
                } else {
                    panic!("Unsupported argument: {:?}", to_expand);
                }
            }
        } else {
            dollar_last = false;
        }
    }
    builder.push(&argument[copied_to_builder..]);
    builder
}

fn calculate_natives_dirname(artifacts: &[GameLibraryArtifact]) -> String {
    let mut hashes = HashSet::new();

    for artifact in artifacts {
        let mut hash = [0_u8; 20];
        let Some(sha1) = &artifact.sha1 else {
            continue;
        };
        if hex::decode_to_slice(sha1.as_str(), &mut hash).is_ok() {
            hashes.insert(hash);
        }
    }

    let mut combined = [0_u8; 20];
    for hash in hashes {
        for i in 0..20 {
            combined[i] ^= hash[i];
        }
    }
    hex::encode(combined)
}

#[derive(thiserror::Error, Debug)]
pub enum LoadJavaRuntimeError {
    #[error("Failed to load remote content:\n{0}")]
    Reqwest(#[from] reqwest::Error),
    #[error("Failed to perform I/O operation:\n{0}")]
    IoError(#[from] std::io::Error),
    #[error("Failed to load metadata:\n{0}")]
    MetaLoadError(#[from] MetaLoadError),
    #[error("Hash isn't a valid sha1 hash:\n{0}")]
    InvalidHash(Ustr),
    #[error("Unknown platform")]
    UnknownPlatform,
    #[error("Unknown component for platform")]
    UnknownComponentForPlatform,
    #[error("Mojang runtime path is invalid")]
    InvalidComponentPath,
    #[error("Downloaded file had wrong response size. Expected {0}, got {1}")]
    WrongResponseSize(usize, usize),
    #[error("Downloaded file had wrong raw size")]
    WrongRawSize,
    #[error("Failed to decompress file")]
    Lzma(std::io::Error),
    #[error("Downloaded file had the wrong hash")]
    WrongHash,
    #[error("Unable to find binary")]
    UnableToFindBinary,
    #[error("Unable to find external binary, needed Java {0}, got Java {1:?}")]
    UnableToFindExternalBinary(u32, Vec<u32>),
}

const JAVA_DOWNLOAD_CONCURRENCY: usize = 64;
const ASSET_DOWNLOAD_CONCURRENCY: usize = 96;
const LIBRARY_DOWNLOAD_CONCURRENCY: usize = 64;

/// Use identical checks in both modes. The callback returns the progress credit for a valid file.
fn verify_files<T: Send>(
    files: Vec<T>,
    parallel: bool,
    verified_size: impl Fn(&T) -> Option<usize> + Send + Sync,
) -> (Vec<T>, usize) {
    let verified = std::sync::atomic::AtomicUsize::new(0);
    let missing = |file: &T| {
        if let Some(bytes) = verified_size(file) {
            verified.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
            false
        } else {
            true
        }
    };
    let pending = if parallel {
        crate::ensure_rayon_pool();
        files.into_par_iter().filter(missing).collect()
    } else {
        files.into_iter().filter(missing).collect()
    };
    (pending, verified.into_inner())
}

async fn do_java_runtime_load(
    http_client: &crate::HttpClientProvider,
    gameplay: &aurora::gameplay::Gameplay,
    runtime_component_dir: PathBuf,
    fresh_install: bool,
    runtime: Arc<JavaRuntimeComponentManifest>,
    java_runtime_tracker: &ProgressTracker,
) -> Result<PathBuf, LoadJavaRuntimeError> {
    struct JavaFileWork {
        path: PathBuf,
        #[cfg(unix)]
        executable: bool,
        expected_hash: [u8; 20],
        raw_size: u64,
        download_url: Ustr,
        download_size: usize,
        lzma: bool,
    }

    let mut links = HashMap::new();
    let mut dirs_to_create = Vec::new();
    let mut files = Vec::with_capacity(runtime.files.len());
    let mut total_size = 0u64;

    for (filename, contents) in &runtime.files {
        if !path_is_normal(filename) {
            continue;
        }

        let path = runtime_component_dir.join(filename);

        match contents {
            JavaRuntimeComponentFile::Directory => {
                dirs_to_create.push(path);
            },
            JavaRuntimeComponentFile::File { executable: _executable, downloads } => {
                let mut expected_hash = [0u8; 20];
                let Ok(_) = hex::decode_to_slice(downloads.raw.sha1.as_str(), &mut expected_hash) else {
                    return Err(LoadJavaRuntimeError::InvalidHash(downloads.raw.sha1));
                };

                let raw_size = u64::from(downloads.raw.size);
                total_size += raw_size;

                let (lzma, download_size, download_url) = if let Some(lzma) = &downloads.lzma {
                    (true, lzma.size as usize, lzma.url)
                } else {
                    (false, downloads.raw.size as usize, downloads.raw.url)
                };

                files.push(JavaFileWork {
                    path,
                    #[cfg(unix)]
                    executable: *_executable,
                    expected_hash,
                    raw_size,
                    download_url,
                    download_size,
                    lzma,
                });
            },
            JavaRuntimeComponentFile::Link { target } => {
                links.insert(path, target.clone());
            },
        }
    }
    java_runtime_tracker.set_total(total_size as usize);

    let (missing, verified_bytes) = gameplay.run_file_work(move |parallel| {
        for dir in dirs_to_create {
            let _ = std::fs::create_dir_all(dir);
        }
        if fresh_install {
            return (files, 0);
        }
        verify_files(files, parallel, |work| {
            crate::verify_cache::check_verified_sha1(&work.path, work.expected_hash, Some(work.raw_size))
                .then_some(work.raw_size as usize)
        })
    })
    .await
    .map_err(std::io::Error::other)?;

    if verified_bytes > 0 {
        java_runtime_tracker.add_count(verified_bytes);
    }

    if !missing.is_empty() {
        java_runtime_tracker.set_title(Arc::from("Downloading Java Runtime"));

        // Pre-create all unique parent directories once before streaming downloads.
        let mut parent_dirs: FxHashSet<PathBuf> = FxHashSet::default();
        for work in &missing {
            if let Some(parent) = work.path.parent() {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
        tokio::task::spawn_blocking(move || {
            for parent in parent_dirs {
                let _ = std::fs::create_dir_all(parent);
            }
        })
        .await
        .map_err(std::io::Error::other)?;

        let mut stream = futures::stream::iter(missing.into_iter().map(|work| async move {
            let _slot = gameplay.begin_launch_file().await;
            let bytes = download_launch_artifact(
                http_client,
                work.download_url.as_str(),
                Some(work.download_size as u64),
                gameplay,
                None,
            )
            .await
            .map_err(|err| match err {
                aurora::download::StreamDownloadError::Reqwest(e) => LoadJavaRuntimeError::Reqwest(e),
                aurora::download::StreamDownloadError::SizeMismatch { expected, actual } => {
                    LoadJavaRuntimeError::WrongResponseSize(expected as usize, actual as usize)
                },
                other => LoadJavaRuntimeError::IoError(std::io::Error::other(other)),
            })?;
            if bytes.len() != work.download_size {
                return Err(LoadJavaRuntimeError::WrongResponseSize(work.download_size, bytes.len()));
            }

            let raw_size = work.raw_size as usize;
            let expected_hash = work.expected_hash;
            let lzma = work.lzma;
            let path = work.path;
            #[cfg(unix)]
            let executable = work.executable;

            // Fuse decompression, SHA-1 verification, and buffered write into one blocking pass.
            gameplay.run_file_work(move |_| -> Result<(), LoadJavaRuntimeError> {
                if lzma && raw_size >= 1024 * 1024 {
                    // Stream large LZMA files (e.g. JRE lib/modules) directly to a sibling temp file
                    // so we never allocate >100 MiB decompressed buffers in RAM.
                    let mut reader = lzma_rust2::LzmaReader::new_mem_limit(std::io::Cursor::new(&bytes), u32::MAX, None)
                        .map_err(LoadJavaRuntimeError::Lzma)?;
                    let mut part_path = path.clone();
                    part_path.add_extension(format!("{}.part", rand::RngCore::next_u32(&mut rand::thread_rng())));
                    let cleanup = scopeguard::guard(part_path.clone(), |p| {
                        let _ = std::fs::remove_file(p);
                    });

                    let file = std::fs::File::create(&part_path)?;
                    let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
                    let mut hasher = Sha1::new();
                    let mut buf = vec![0u8; 128 * 1024];
                    let mut written = 0usize;
                    loop {
                        let n = std::io::Read::read(&mut reader, &mut buf).map_err(LoadJavaRuntimeError::Lzma)?;
                        if n == 0 {
                            break;
                        }
                        written += n;
                        if written > raw_size {
                            return Err(LoadJavaRuntimeError::WrongRawSize);
                        }
                        hasher.update(&buf[..n]);
                        writer.write_all(&buf[..n])?;
                    }
                    if written != raw_size {
                        return Err(LoadJavaRuntimeError::WrongRawSize);
                    }
                    if expected_hash != *hasher.finalize() {
                        return Err(LoadJavaRuntimeError::WrongHash);
                    }
                    writer.flush()?;
                    let meta = writer.get_ref().metadata().ok();
                    drop(writer);

                    #[cfg(unix)]
                    if executable {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(&part_path, std::fs::Permissions::from_mode(0o755));
                    }

                    std::fs::rename(&part_path, &path)?;
                    scopeguard::ScopeGuard::into_inner(cleanup);
                    if let Some(meta) = meta {
                        crate::verify_cache::record_verified_sha1_from_meta(&path, &meta, expected_hash);
                    } else {
                        crate::verify_cache::record_verified_sha1(&path, expected_hash);
                    }
                    return Ok(());
                }

                let decompressed;
                let raw_bytes: &[u8] = if lzma {
                    let mut reader = lzma_rust2::LzmaReader::new_mem_limit(std::io::Cursor::new(&bytes), u32::MAX, None)
                        .map_err(LoadJavaRuntimeError::Lzma)?;
                    let mut output = Vec::with_capacity(raw_size);
                    std::io::Read::read_to_end(&mut reader, &mut output).map_err(LoadJavaRuntimeError::Lzma)?;
                    decompressed = output;
                    &decompressed
                } else {
                    &bytes
                };

                if raw_bytes.len() != raw_size {
                    return Err(LoadJavaRuntimeError::WrongRawSize);
                }

                let actual_hash = Sha1::digest(raw_bytes);
                if expected_hash != *actual_hash {
                    return Err(LoadJavaRuntimeError::WrongHash);
                }

                write_and_record_verified(&path, raw_bytes, expected_hash)?;

                #[cfg(unix)]
                if executable {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
                }

                Ok(())
            })
            .await
            .map_err(std::io::Error::other)??;

            java_runtime_tracker.add_count(raw_size);
            Ok(())
        }))
        .buffer_unordered(JAVA_DOWNLOAD_CONCURRENCY);

        while let Some(res) = stream.next().await {
            res?;
        }
    }

    if !links.is_empty() {
        let runtime_component_dir_clone = runtime_component_dir.clone();
        tokio::task::spawn_blocking(move || {
            for (path, target) in links {
                if let Some(parent) = path.parent()
                    && let Ok(absolute_target) = parent.join(target).canonicalize()
                    && absolute_target.starts_with(&runtime_component_dir_clone)
                {
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(absolute_target, path);

                    #[cfg(windows)]
                    if absolute_target.is_dir() {
                        let _ = std::os::windows::fs::symlink_dir(absolute_target, path);
                    } else {
                        let _ = std::os::windows::fs::symlink_file(absolute_target, path);
                    }
                }
            }
        })
        .await
        .map_err(std::io::Error::other)?;
    }

    let bin_java = runtime_component_dir.join("bin/java");
    if let Ok(bin_java) = bin_java.canonicalize() {
        return Ok(bin_java);
    }

    let bin_javaw = runtime_component_dir.join("bin/javaw.exe");
    if let Ok(bin_javaw) = bin_javaw.canonicalize() {
        return Ok(bin_javaw);
    }

    let jre_bundle_path = runtime_component_dir.join("jre.bundle/Contents/Home/bin/java");
    if let Ok(jre_bundle_path) = jre_bundle_path.canonicalize() {
        return Ok(jre_bundle_path);
    }

    let legacy_exe = runtime_component_dir.join("MinecraftJava.exe");
    if let Ok(legacy_exe) = legacy_exe.canonicalize() {
        return Ok(legacy_exe);
    }

    Err(LoadJavaRuntimeError::UnableToFindBinary)
}

#[derive(thiserror::Error, Debug)]
pub enum LoadAssetObjectsError {
    #[error("Failed to load remote content")]
    Reqwest(#[from] reqwest::Error),
    #[error("Failed to perform I/O operation")]
    IoError(#[from] std::io::Error),
    #[error("Hash isn't a valid sha1 hash\n{0}")]
    InvalidHash(Ustr),
    #[error("Downloaded file had wrong response size. Expected {0}, got {1}")]
    WrongResponseSize(usize, usize),
    #[error("Downloaded file had the wrong hash")]
    WrongHash,
    #[error("Failed to load metadata:\n{0}")]
    MetaLoadError(#[from] MetaLoadError),
}

async fn do_asset_objects_load(
    http_client: &crate::HttpClientProvider,
    gameplay: &aurora::gameplay::Gameplay,
    assets_index: Arc<AssetsIndex>,
    assets_objects_dir: Arc<Path>,
    assets_tracker: &ProgressTracker,
) -> Result<(), LoadAssetObjectsError> {
    struct AssetWork {
        hash_str: Ustr,
        expected_hash: [u8; 20],
        size: u64,
        path: PathBuf,
    }

    let mut work_items = Vec::with_capacity(assets_index.objects.len());
    let mut total_size = 0u64;
    let mut seen_hashes = FxHashSet::with_capacity_and_hasher(assets_index.objects.len(), Default::default());

    for (_, asset) in &assets_index.objects {
        let mut expected_hash = [0u8; 20];
        let Ok(_) = hex::decode_to_slice(asset.hash.as_str(), &mut expected_hash) else {
            return Err(LoadAssetObjectsError::InvalidHash(asset.hash));
        };
        let asset_size = u64::from(asset.size);
        total_size += asset_size;
        if !seen_hashes.insert(expected_hash) {
            // Multiple logical asset paths can share the same content-addressed object hash;
            // still account for its tracker weight once verified.
            assets_tracker.add_count(asset.size as usize);
            continue;
        }
        let mut path = assets_objects_dir.join(&asset.hash[..2]);
        path.push(asset.hash.as_str());
        work_items.push(AssetWork {
            hash_str: asset.hash,
            expected_hash,
            size: asset_size,
            path,
        });
    }

    assets_tracker.set_total(total_size as usize);

    let (missing, verified_bytes) = gameplay.run_file_work(move |parallel| {
        verify_files(work_items, parallel, |work| {
            crate::verify_cache::check_verified_sha1(&work.path, work.expected_hash, Some(work.size))
                .then_some(work.size as usize)
        })
    })
    .await
    .map_err(std::io::Error::other)?;

    if verified_bytes > 0 {
        assets_tracker.add_count(verified_bytes);
    }

    if missing.is_empty() {
        return Ok(());
    }

    assets_tracker.set_title(Arc::from("Downloading game assets"));

    // Lazily create only the needed hex bucket directories (at most 256, never 4,000 syscalls).
    let mut bucket_created = [false; 256];
    let mut buckets_to_create = Vec::new();
    for work in &missing {
        let idx = work.expected_hash[0] as usize;
        if !bucket_created[idx] {
            bucket_created[idx] = true;
            buckets_to_create.push(assets_objects_dir.join(&work.hash_str[..2]));
        }
    }
    let root_for_dirs = Arc::clone(&assets_objects_dir);
    tokio::task::spawn_blocking(move || {
        let _ = std::fs::create_dir_all(&root_for_dirs);
        for bucket in buckets_to_create {
            let _ = std::fs::create_dir(&bucket);
        }
    })
    .await
    .map_err(std::io::Error::other)?;

    let mut stream = futures::stream::iter(missing.into_iter().map(|work| async move {
        let _slot = gameplay.begin_launch_file().await;
        let url = format!(
            "https://resources.download.minecraft.net/{}/{}",
            &work.hash_str[..2],
            &work.hash_str
        );
        let bytes = download_launch_artifact(http_client, &url, Some(work.size as u64), gameplay, None)
            .await
            .map_err(|err| match err {
                aurora::download::StreamDownloadError::Reqwest(e) => LoadAssetObjectsError::Reqwest(e),
                aurora::download::StreamDownloadError::SizeMismatch { expected, actual } => {
                    LoadAssetObjectsError::WrongResponseSize(expected as usize, actual as usize)
                },
                other => LoadAssetObjectsError::IoError(std::io::Error::other(other)),
            })?;
        if bytes.len() != work.size as usize {
            return Err(LoadAssetObjectsError::WrongResponseSize(work.size as usize, bytes.len()));
        }

        let expected_hash = work.expected_hash;
        let path = work.path;
        let size = work.size as usize;

        // Verify and write in the same job, including small assets in large batches.
        gameplay.run_file_work(move |_| -> Result<(), LoadAssetObjectsError> {
            let actual_hash = Sha1::digest(&bytes);
            if expected_hash != *actual_hash {
                return Err(LoadAssetObjectsError::WrongHash);
            }
            write_and_record_verified(&path, &bytes, expected_hash)?;
            Ok(())
        })
        .await
        .map_err(std::io::Error::other)??;

        assets_tracker.add_count(size);
        Ok(())
    }))
    .buffer_unordered(ASSET_DOWNLOAD_CONCURRENCY);

    while let Some(res) = stream.next().await {
        res?;
    }

    Ok(())
}

#[derive(thiserror::Error, Debug)]
pub enum LoadLibrariesError {
    #[error("Failed to load remote content")]
    Reqwest(#[from] reqwest::Error),
    #[error("Failed to perform I/O operation")]
    IoError(#[from] std::io::Error),
    #[error("Hash isn't a valid sha1 hash\n{0}")]
    InvalidHash(Ustr),
    #[error("Downloaded file had wrong response size. Expected {0}, got {1}")]
    WrongResponseSize(usize, usize),
    #[error("Downloaded file had the wrong hash")]
    WrongHash,
    #[error("Illegal library path {0}, directory traversal?")]
    IllegalLibraryPath(Ustr),
}

pub(crate) async fn do_libraries_load(
    http_client: &dyn aurora::gameplay::DownloadClient,
    gameplay: &aurora::gameplay::Gameplay,
    artifacts: &[GameLibraryArtifact],
    libraries_dir: Arc<Path>,
    libraries_tracker: &ProgressTracker,
) -> Result<Vec<(Ustr, PathBuf)>, LoadLibrariesError> {
    struct LibraryWork {
        raw_path: Ustr,
        artifact_path: PathBuf,
        url: Ustr,
        expected_hash: Option<[u8; 20]>,
        expected_size: Option<u64>,
        tracker_size: usize,
    }

    let mut total_size = 0usize;
    let mut results = Vec::with_capacity(artifacts.len());
    let mut work_items = Vec::with_capacity(artifacts.len());

    for artifact in artifacts {
        let expected_hash = if let Some(sha1) = &artifact.sha1 {
            let mut expected_hash = [0u8; 20];
            let Ok(_) = hex::decode_to_slice(sha1.as_str(), &mut expected_hash) else {
                return Err(LoadLibrariesError::InvalidHash(*sha1));
            };
            Some(expected_hash)
        } else {
            None
        };

        if !path_is_normal(artifact.path.as_str()) {
            return Err(LoadLibrariesError::IllegalLibraryPath(artifact.path));
        }

        let artifact_path = libraries_dir.join(artifact.path.as_str());
        if artifact_path.parent().is_none() {
            return Err(LoadLibrariesError::IllegalLibraryPath(artifact.path));
        }

        let tracker_size = artifact.size.unwrap_or(1_000_000) as usize;
        total_size += tracker_size;
        results.push((artifact.path, artifact_path.clone()));
        work_items.push(LibraryWork {
            raw_path: artifact.path,
            artifact_path,
            url: artifact.url,
            expected_hash,
            expected_size: artifact.size.map(u64::from),
            tracker_size,
        });
    }

    libraries_tracker.set_total(total_size);

    let (missing, verified_bytes) = gameplay.run_file_work(move |parallel| {
        verify_files(work_items, parallel, |work| {
            let valid = if let Some(expected_hash) = work.expected_hash {
                crate::verify_cache::check_verified_sha1(&work.artifact_path, expected_hash, work.expected_size)
            } else {
                work.artifact_path.is_file()
            };
            valid.then_some(work.tracker_size)
        })
    })
    .await
    .map_err(std::io::Error::other)?;

    if verified_bytes > 0 {
        libraries_tracker.add_count(verified_bytes);
    }

    if !missing.is_empty() {
        libraries_tracker.set_title(Arc::from("Downloading game libraries"));

        let mut parents: FxHashSet<PathBuf> = FxHashSet::default();
        for work in &missing {
            if let Some(parent) = work.artifact_path.parent() {
                parents.insert(parent.to_path_buf());
            }
        }
        let lib_root = Arc::clone(&libraries_dir);
        tokio::task::spawn_blocking(move || {
            let _ = std::fs::create_dir_all(&lib_root);
            for parent in parents {
                let _ = std::fs::create_dir_all(parent);
            }
        })
        .await
        .map_err(std::io::Error::other)?;

        let mut stream = futures::stream::iter(missing.into_iter().map(|work| async move {
            let _slot = gameplay.begin_launch_file().await;
            let _ = work.raw_path;
            let bytes = download_launch_artifact(
                http_client,
                work.url.as_str(),
                work.expected_size,
                gameplay,
                None,
            )
            .await
            .map_err(|err| match err {
                aurora::download::StreamDownloadError::Reqwest(e) => LoadLibrariesError::Reqwest(e),
                aurora::download::StreamDownloadError::SizeMismatch { expected, actual } => {
                    LoadLibrariesError::WrongResponseSize(expected as usize, actual as usize)
                },
                other => LoadLibrariesError::IoError(std::io::Error::other(other)),
            })?;

            if let Some(expected_size) = work.expected_size && bytes.len() != expected_size as usize {
                return Err(LoadLibrariesError::WrongResponseSize(expected_size as usize, bytes.len()));
            }

            let expected_hash = work.expected_hash;
            let artifact_path = work.artifact_path;
            let tracker_size = work.tracker_size;

            gameplay.run_file_work(move |_| -> Result<(), LoadLibrariesError> {
                if let Some(expected_hash) = expected_hash {
                    let actual_hash = Sha1::digest(&bytes);
                    if expected_hash != *actual_hash {
                        return Err(LoadLibrariesError::WrongHash);
                    }
                    write_and_record_verified(&artifact_path, &bytes, expected_hash)?;
                } else {
                    std::fs::write(&artifact_path, &bytes)?;
                }
                Ok(())
            })
            .await
            .map_err(std::io::Error::other)??;

            libraries_tracker.add_count(tracker_size);
            Ok(())
        }))
        .buffer_unordered(LIBRARY_DOWNLOAD_CONCURRENCY);

        while let Some(res) = stream.next().await {
            res?;
        }
    }

    Ok(results)
}

pub enum ArgumentExpansionKey {
    NativesDirectory,
    LibrariesDirectory,
    ClasspathSeparator,
    LauncherName,
    LauncherVersion,
    Classpath,
    AuthPlayerName,
    VersionName,
    GameDirectory,
    AssetsRoot,
    AssetsIndexName,
    AuthUuid,
    AuthAccessToken,
    Clientid,
    AuthXuid,
    VersionType,
    QuickPlayPath,
    UserProperties,
    UserType,
    ResolutionWidth,
    ResolutionHeight,
    QuickPlaySingleplayer,
    QuickPlayMultiplayer,
    QuickPlayRealms,
}

impl ArgumentExpansionKey {
    pub fn from_str(string: &str) -> Option<Self> {
        match string {
            "natives_directory" => Some(Self::NativesDirectory),
            "library_directory" => Some(Self::LibrariesDirectory),
            "classpath_separator" => Some(Self::ClasspathSeparator),
            "launcher_name" => Some(Self::LauncherName),
            "launcher_version" => Some(Self::LauncherVersion),
            "classpath" => Some(Self::Classpath),
            "auth_player_name" => Some(Self::AuthPlayerName),
            "version_name" => Some(Self::VersionName),
            "game_directory" => Some(Self::GameDirectory),
            "assets_root" | "game_assets" => Some(Self::AssetsRoot),
            "assets_index_name" => Some(Self::AssetsIndexName),
            "auth_uuid" => Some(Self::AuthUuid),
            "auth_access_token" | "auth_session" => Some(Self::AuthAccessToken),
            "clientid" => Some(Self::Clientid),
            "auth_xuid" => Some(Self::AuthXuid),
            "version_type" => Some(Self::VersionType),
            "quickPlayPath" => Some(Self::QuickPlayPath),
            "user_properties" => Some(Self::UserProperties),
            "user_type" => Some(Self::UserType),
            "resolution_width" => Some(Self::ResolutionWidth),
            "resolution_height" => Some(Self::ResolutionHeight),
            "quickPlaySingleplayer" => Some(Self::QuickPlaySingleplayer),
            "quickPlayMultiplayer" => Some(Self::QuickPlayMultiplayer),
            "quickPlayRealms" => Some(Self::QuickPlayRealms),
            _ => None,
        }
    }
}

pub struct LaunchRuleContext {
    pub is_demo_user: bool,
    pub custom_resolution: Option<(u32, u32)>,
    pub quick_play: Option<QuickPlayLaunch>,
}

impl LaunchRuleContext {
    pub fn collect_libraries(
        &self,
        libraries: &[GameLibrary],
        artifacts: &mut Vec<GameLibraryArtifact>,
        natives_to_extract: &mut HashMap<Ustr, GameLibraryExtractOptions>,
    ) {
        let os_name = match std::env::consts::OS {
            "linux" => Some(OsName::Linux),
            "macos" => Some(OsName::Osx),
            "windows" => Some(OsName::Windows),
            _ => None,
        };

        // Remove duplicate libraries
        let mut deduplicated_libraries: HashMap<String, (GameLibrary, Vec<isize>)> = HashMap::new();
        for library in libraries {
            if let Some(rules) = &library.rules && !self.check_rules(rules) {
                continue;
            }

            let coordinate = MavenCoordinate::create(&library.name);

            let coordinate_id = if let Some(specifier) = coordinate.specifier {
                format!("{}:{}:{}", coordinate.group_id, coordinate.artifact_id, specifier)
            } else {
                format!("{}:{}", coordinate.group_id, coordinate.artifact_id)
            };

            let version_id = coordinate.version_id();
            if let Some((_, existing_library_version)) = deduplicated_libraries.get(&coordinate_id) {
                let mut ordering = Ordering::Equal;
                for (left, right) in version_id.iter().zip(existing_library_version.iter()) {
                    let cmp = left.cmp(right);
                    if cmp != Ordering::Equal {
                        ordering = cmp;
                        break;
                    }
                }
                if ordering == Ordering::Equal {
                    ordering = version_id.len().cmp(&existing_library_version.len());
                }
                if ordering == Ordering::Less {
                    continue;
                }
            }

            deduplicated_libraries.insert(coordinate_id, (library.clone(), version_id));
        }

        for library in deduplicated_libraries.into_values().map(|v| v.0) {
            if let Some(artifact) = &library.downloads.artifact {
                let empty = if let Some(artifact_size) = artifact.size && artifact_size <= 22 {
                    true
                } else {
                    false
                };
                if !empty {
                    artifacts.push(artifact.clone());
                }
            }

            if let Some(platform_natives) = &library.natives
                && let Some(classifiers) = &library.downloads.classifiers
                && let Some(os_name) = os_name
                && let Some(natives_id) = platform_natives.get(&os_name)
                && let Some(natives) = classifiers.get(natives_id)
            {
                artifacts.push(natives.clone());
                if let Some(extract) = &library.extract {
                    natives_to_extract.insert(natives.path, extract.clone());
                }
            }
        }
    }

    pub fn check_rules(&self, rules: &[Rule]) -> bool {
        let mut allowed = false;
        for rule in rules {
            if self.check_rule(rule) {
                allowed = match rule.action {
                    RuleAction::Allow => true,
                    RuleAction::Disallow => false,
                };
            }
        }
        allowed
    }

    pub fn check_rule(&self, rule: &Rule) -> bool {
        if let Some(features) = &rule.features {
            if features.is_demo_user && !self.is_demo_user {
                return false;
            }
            if features.has_custom_resolution && self.custom_resolution.is_none() {
                return false;
            }
            if features.has_quick_plays_support {
                // We use quick play, but we don't need the quick play file to
                // be generated by the client so we set this to false
                return false;
            }
            if features.is_quick_play_singleplayer && !matches!(self.quick_play, Some(QuickPlayLaunch::Singleplayer(_))) {
                return false;
            }
            if features.is_quick_play_multiplayer && !matches!(self.quick_play, Some(QuickPlayLaunch::Multiplayer(_))) {
                return false;
            }
            if features.is_quick_play_realms && !matches!(self.quick_play, Some(QuickPlayLaunch::Realms(_))) {
                return false;
            }
        }

        if let Some(os) = &rule.os {
            if let Some(name) = &os.name {
                let matches = match name {
                    OsName::Linux => std::env::consts::OS == "linux",
                    OsName::Osx => std::env::consts::OS == "macos",
                    OsName::Windows => std::env::consts::OS == "windows",
                };
                if !matches {
                    return false;
                }
            }
            if let Some(arch) = &os.arch {
                match arch {
                    OsArch::Arm64 => {
                        if std::env::consts::ARCH != "aarch64" {
                            return false;
                        }
                    },
                    OsArch::X86 => {
                        if std::env::consts::ARCH != "x86" {
                            return false;
                        }
                    },
                }
            }
            if let Some(version) = &os.version && let Ok(regex) = Regex::new(version.as_str()) {
                static OS_VERSION: OnceLock<String> = OnceLock::new();
                let os_version = OS_VERSION.get_or_init(|| format!("{}", os_info::get().version()));
                if !regex.is_match(os_version) {
                    return false;
                }
            }
        }

        true
    }
}

fn user_jvm_flags(configuration: &InstanceConfiguration) -> Vec<String> {
    match &configuration.jvm_flags {
        Some(jvm_flags) if jvm_flags.enabled => {
            aurora::args::split_command_args(&jvm_flags.flags).unwrap_or_else(|err| {
                log::warn!("Invalid JVM flags quoting ({err}); falling back to whitespace split");
                jvm_flags.flags.split_whitespace().map(str::to_owned).collect()
            })
        },
        _ => Vec::new(),
    }
}

/// Ordinary launches fall back to Java defaults. Comparisons need both sides to be viable.
fn worker_policy(
    launch: &InstanceConfiguration,
    require_worker_support: bool,
    java_major: Option<u32>,
    available: usize,
    inherited_options: bool,
) -> Result<bool, LaunchError> {
    // Malformed quoting follows the same conservative rule as the settings page.
    let supported = !inherited_options
        && launch
            .jvm_flags
            .as_ref()
            .filter(|flags| flags.enabled)
            .map_or_else(|| Ok(Vec::new()), |flags| aurora::args::split_command_args(&flags.flags))
            .is_ok_and(|flags| aurora::performance::worker_argument(available, java_major, &flags).is_some());
    if require_worker_support && !supported {
        return Err(LaunchError::WorkerComparisonUnavailable);
    }
    Ok(supported && launch.reduce_java_workers)
}

/// Performance mode always tunes the collector. Balanced does so for Ephemera, whose players notice Java's default
/// pauses, but only on the Java that Aurora supplies: a custom one may not include the collector and would not start.
fn gc_tuning(configuration: &InstanceConfiguration, has_ephemera: impl FnOnce() -> bool) -> Option<GcTuning> {
    let custom_java = configuration.jvm_binary.as_ref().is_some_and(|binary| binary.enabled);
    match configuration.performance_mode {
        PerformanceMode::Performance => Some(GcTuning::Full),
        PerformanceMode::Balanced if configuration.loader == Loader::Fabric && !custom_java && has_ephemera() => {
            Some(GcTuning::Collector)
        },
        _ => None,
    }
}

/// Parse custom flags once so the memory policy and the child JVM see the same values.
fn instance_jvm_arguments(
    configuration: &InstanceConfiguration,
    java_major: Option<u32>,
    host: Option<aurora::performance::HostMemory>,
    tuning: Option<GcTuning>,
    inherited_heap: aurora::performance::InheritedHeap,
) -> Vec<String> {
    let user_flags = user_jvm_flags(configuration);
    let memory = configuration.memory.filter(|m| m.enabled).map(|m| (m.min, m.max));
    let performance = host
        .zip(java_major)
        .zip(tuning)
        .map(|((host, java_major), tuning)| (host, java_major, tuning));
    let mut args = aurora::performance::memory_arguments(memory, performance, &user_flags, inherited_heap);
    if performance.is_some() {
        log::info!("Java tuning for {:?} mode (Java {java_major:?}): {args:?}", configuration.performance_mode);
    }
    if configuration.reduce_java_workers
        && let Ok(available) = std::thread::available_parallelism()
        && let Some(flag) = aurora::performance::worker_argument(available.get(), java_major, &user_flags)
    {
        args.push(flag);
    }
    args.extend(user_flags);
    args
}

#[cfg(test)]
mod performance_tests {
    use schema::{
        instance::{
            InstanceConfiguration, InstanceJvmBinaryConfiguration, InstanceJvmFlagsConfiguration, InstanceMemoryConfiguration,
        },
        loader::Loader,
    };

    use super::{GcTuning, PerformanceMode, gc_tuning, worker_policy};

    // Isolate launch fixtures from the developer's actual Java environment.
    fn instance_jvm_arguments(
        configuration: &InstanceConfiguration,
        java_major: Option<u32>,
        host: Option<aurora::performance::HostMemory>,
    ) -> Vec<String> {
        let tuning = gc_tuning(configuration, || false);
        super::instance_jvm_arguments(configuration, java_major, host, tuning, Default::default())
    }

    #[test]
    fn balanced_mode_tunes_the_collector_only_for_ephemera_on_supplied_java() {
        let mut config = configuration(Some(4096), "");
        assert_eq!(gc_tuning(&config, || false), Some(GcTuning::Full));
        config.performance_mode = PerformanceMode::Balanced;
        assert_eq!(gc_tuning(&config, || false), None);
        assert_eq!(gc_tuning(&config, || true), Some(GcTuning::Collector));
        let args = |config: &InstanceConfiguration| {
            super::instance_jvm_arguments(config, Some(25), HOST, gc_tuning(config, || true), Default::default())
        };
        assert_eq!(args(&config), ["-Xms512m", "-Xmx4096m", "-XX:+UseZGC"]);

        config.jvm_flags.as_mut().unwrap().flags = "-XX:+UseG1GC".into();
        assert_eq!(args(&config), ["-Xms512m", "-Xmx4096m", "-XX:+UseG1GC"]);

        config.jvm_binary = Some(InstanceJvmBinaryConfiguration { enabled: true, path: None });
        assert_eq!(gc_tuning(&config, || true), None);
        config.jvm_binary = None;
        config.loader = Loader::Vanilla;
        assert_eq!(gc_tuning(&config, || true), None);
        config.loader = Loader::Fabric;
        config.performance_mode = PerformanceMode::Efficient;
        assert_eq!(gc_tuning(&config, || true), None);
    }

    #[test]
    fn serial_and_parallel_verification_report_the_same_missing_files_and_progress() {
        for parallel in [false, true] {
            let files = vec![0usize, 1, 2, 3, 4, 5];
            let checked = super::verify_files(files, parallel, |size| (size % 2 == 0).then_some(*size));
            assert_eq!(checked, (vec![1, 3, 5], 6));
        }
    }

    /// Run alone with --ignored --nocapture so the process CPU sample covers only this benchmark.
    #[tokio::test]
    #[ignore]
    async fn bench_gameplay_verification() {
        use std::{fs, time::Instant};
        use aurora::gameplay::{Gameplay, Limits};
        use sha1::{Digest, Sha1};

        const FILES: usize = 128;
        const SIZE: usize = 256 * 1024;
        // Short runs are noisy for Windows CPU accounting. Repeat the small working set
        // to get a multi-second sample without filling the temporary directory.
        const PASSES: usize = 256;
        let root = std::env::temp_dir().join(format!("aurora-file-bench-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let paths: Vec<_> = (0..FILES).map(|i| root.join(format!("asset-{i}"))).collect();
        let _cleanup = scopeguard::guard((), |_| {
            for path in &paths {
                let _ = fs::remove_file(path);
            }
            let _ = fs::remove_dir(&root);
        });
        let mut payload = vec![0x5a; SIZE];
        let mut hashes = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            payload[0] = i as u8;
            fs::write(path, &payload).unwrap();
            hashes.push(<[u8; 20]>::from(Sha1::digest(&payload)));
        }
        let mode = Gameplay::default();
        crate::ensure_rayon_pool();
        // Reverse the order in the second pair. Re-read the same 32 MiB to measure verification
        // under a warm filesystem cache, without using the launcher's cache of prior hashes.
        for quiet_launcher in [false, true, true, false] {
            mode.set_limits(Limits {
                quiet_launcher,
                ..Default::default()
            });
            let work: Vec<_> = paths.iter().cloned().zip(hashes.iter().copied()).cycle().take(FILES * PASSES).collect();
            #[cfg(windows)]
            let before = aurora::system_activity::Counters::read();
            let start = Instant::now();
            let (missing, bytes) = mode.run_file_work(move |parallel| {
                super::verify_files(work, parallel, |(path, hash)| {
                    crate::fs::check_sha1_hash(path, *hash).unwrap().then_some(SIZE)
                })
            }).await.unwrap();
            let elapsed = start.elapsed();
            assert!(missing.is_empty());
            assert_eq!(bytes, FILES * SIZE * PASSES);
            #[cfg(windows)]
            let cpu = aurora::system_activity::Counters::read().activity_since(&before).launcher_percent;
            #[cfg(not(windows))]
            let cpu = None::<f64>;
            let cpu = cpu.map(|value| format!("{value:.2}%")).unwrap_or_else(|| "unknown".into());
            eprintln!(
                "quiet={quiet_launcher} verified={} MiB elapsed={elapsed:?} process_cpu={cpu}",
                bytes >> 20
            );
        }
    }

    const HOST: Option<aurora::performance::HostMemory> = Some(aurora::performance::HostMemory {
        total_mib: 16384,
        available_mib: 12288,
    });

    fn configuration(memory_mib: Option<u32>, jvm_flags: &str) -> InstanceConfiguration {
        let mut configuration = InstanceConfiguration::new("1.21.11".into(), Loader::Fabric);
        configuration.performance_mode = PerformanceMode::Performance;
        configuration.memory = memory_mib.map(|max| InstanceMemoryConfiguration {
            enabled: true,
            min: 512,
            max,
        });
        configuration.jvm_flags = Some(InstanceJvmFlagsConfiguration {
            enabled: true,
            flags: jvm_flags.into(),
        });
        configuration
    }

    #[test]
    fn worker_comparison_rejects_ineffective_runs_on_either_side() {
        for reduced in [true, false] {
            let mut launch = configuration(None, "");
            launch.reduce_java_workers = reduced;
            assert_eq!(worker_policy(&launch, true, Some(21), 8, false).unwrap(), reduced);
            assert!(worker_policy(&launch, true, Some(8), 8, false).is_err());
            assert!(worker_policy(&launch, true, Some(21), 4, false).is_err());
            assert!(worker_policy(&launch, true, Some(21), 8, true).is_err());
            launch.jvm_flags.as_mut().unwrap().flags = "-XX:ParallelGCThreads=2".into();
            assert!(worker_policy(&launch, true, Some(21), 8, false).is_err());
        }
    }

    #[test]
    fn invalid_flag_quoting_skips_tuning_until_the_override_is_fixed_or_disabled() {
        let mut launch = configuration(None, "-Dlabel=\"unfinished");
        launch.reduce_java_workers = true;
        assert!(!worker_policy(&launch, false, Some(21), 8, false).unwrap());
        assert!(worker_policy(&launch, true, Some(21), 8, false).is_err());
        launch.jvm_flags.as_mut().unwrap().enabled = false;
        assert!(worker_policy(&launch, false, Some(21), 8, false).unwrap());
    }

    #[test]
    fn inherited_workers_skip_ordinary_tuning_without_changing_saved_settings() {
        let mut saved = configuration(None, "");
        saved.reduce_java_workers = true;
        let mut launch = saved.clone();
        launch.reduce_java_workers = worker_policy(&launch, false, Some(21), 8, true).unwrap();
        assert!(!launch.reduce_java_workers);
        assert!(saved.reduce_java_workers);
        assert!(instance_jvm_arguments(&launch, Some(21), None).is_empty());
    }

    #[test]
    fn worker_sizing_is_independent_of_the_gc_preset() {
        let mut config = configuration(None, "");
        config.performance_mode = PerformanceMode::Balanced;
        config.reduce_java_workers = true;
        let available = std::thread::available_parallelism().map_or(0, |n| n.get());
        let expected = aurora::performance::worker_argument(available, Some(21), &[]);
        assert_eq!(instance_jvm_arguments(&config, Some(21), None), expected.into_iter().collect::<Vec<_>>());
        assert!(instance_jvm_arguments(&config, Some(8), HOST).is_empty());
        config.jvm_flags.as_mut().unwrap().flags = "-XX:ActiveProcessorCount=3".into();
        assert_eq!(instance_jvm_arguments(&config, Some(21), HOST), ["-XX:ActiveProcessorCount=3"]);
    }

    #[test]
    fn explicit_heap_flags_replace_conflicting_instance_sizes() {
        for mode in PerformanceMode::ALL {
            for flags in ["-Xmx2g", "-XX:MaxHeapSize=2048M", "-XX:InitialHeapSize=512m", "-Xms1g"] {
                let mut config = configuration(Some(8192), flags);
                config.performance_mode = mode;
                config.memory.as_mut().unwrap().min = 4096;
                let args = instance_jvm_arguments(&config, Some(25), HOST);
                assert!(!args.iter().any(|arg| arg == "-Xms4096m"), "{mode:?}: {args:?}");
                assert_eq!(args.last().unwrap(), flags);
            }
        }
    }

    #[test]
    fn a_chosen_heap_is_pinned_and_pre_touched() {
        assert_eq!(
            instance_jvm_arguments(&configuration(Some(4096), ""), Some(21), HOST),
            [
                "-Xmx4096m",
                "-Xms4096m",
                "-XX:+AlwaysPreTouch",
                "-XX:+UseZGC",
                "-XX:+ZGenerational"
            ]
        );
    }

    #[test]
    fn automatic_pinning_preserves_custom_heap_elasticity() {
        for flag in ["-XX:SoftMaxHeapSize=2g", "-XX:ZUncommitDelay=60", "-XX:+ZUncommit"] {
            assert_eq!(
                instance_jvm_arguments(&configuration(Some(4096), flag), Some(25), HOST),
                ["-Xms512m", "-Xmx4096m", "-XX:+UseZGC", flag]
            );
        }
        for (java, flag) in [(25, "-XX:InitialRAMPercentage=1.5"), (17, "-XX:InitialRAMFraction=64")] {
            for mode in PerformanceMode::ALL {
                let mut cfg = configuration(Some(4096), flag);
                cfg.performance_mode = mode;
                let args = instance_jvm_arguments(&cfg, Some(java), HOST);
                assert!(args.iter().any(|arg| arg == "-Xmx4096m"));
                assert!(!args.iter().any(|arg| arg.starts_with("-Xms") || arg == "-XX:+AlwaysPreTouch"));
                assert_eq!(args.last().unwrap(), flag);
            }
        }
    }

    #[test]
    fn relative_heap_limits_reach_java_without_a_saved_heap_override() {
        for (java, flag) in [(25, "-XX:MaxRAMPercentage=25.0"), (17, "-XX:MaxRAMFraction=4")] {
            for mode in PerformanceMode::ALL {
                let mut cfg = configuration(Some(4096), &format!("-XX:MaxRAM=8g {flag}"));
                cfg.performance_mode = mode;
                let args = instance_jvm_arguments(&cfg, Some(java), HOST);
                assert!(!args.iter().any(|arg| arg.starts_with("-Xm") || arg == "-XX:+AlwaysPreTouch"));
                assert_eq!(args.contains(&"-XX:+UseG1GC".to_owned()), mode == PerformanceMode::Performance);
                assert_eq!(&args[args.len() - 2..], ["-XX:MaxRAM=8g", flag]);
            }
        }
    }

    #[test]
    fn custom_heap_caps_do_not_get_an_incompatible_initial_heap() {
        for flags in ["-Xmx2g", "-XX:MaxHeapSize=2048M", "-Xmx8g -Xmx2097152k"] {
            let args = instance_jvm_arguments(&configuration(Some(4096), flags), Some(25), HOST);
            assert_eq!(args[0], "-Xms512m");
            assert_eq!(args[1], "-XX:+UseG1GC", "{flags}: {args:?}");
            assert!(!args.iter().any(|arg| arg == "-Xmx4096m" || arg == "-XX:+AlwaysPreTouch"));
        }
    }

    #[test]
    fn the_users_own_choices_win() {
        assert_eq!(
            instance_jvm_arguments(&configuration(Some(4096), "-XX:+UseShenandoahGC"), Some(21), HOST),
            ["-Xms512m", "-Xmx4096m", "-XX:+UseShenandoahGC"]
        );
        assert_eq!(
            instance_jvm_arguments(&configuration(Some(4096), "-Xms1g"), Some(25), HOST),
            ["-Xmx4096m", "-XX:+UseZGC", "-Xms1g"]
        );
        assert_eq!(instance_jvm_arguments(&configuration(None, ""), Some(25), HOST), ["-XX:+UseZGC"]);
    }

    #[test]
    fn no_preset_without_a_suitable_java_or_machine() {
        for (java, host) in [(None, HOST), (Some(8), HOST), (Some(21), None)] {
            let args = instance_jvm_arguments(&configuration(Some(4096), ""), java, host);
            assert_eq!(args, ["-Xms512m", "-Xmx4096m"]);
        }
    }

    #[test]
    fn quoted_values_and_disabled_flags_follow_the_command_line() {
        let mut cfg = configuration(Some(4096), r#"-Dlabel="my world" "-Xmx2g""#);
        cfg.performance_mode = PerformanceMode::Balanced;
        assert_eq!(instance_jvm_arguments(&cfg, Some(25), HOST), ["-Xms512m", "-Dlabel=my world", "-Xmx2g"]);
        cfg.jvm_flags.as_mut().unwrap().enabled = false;
        assert_eq!(instance_jvm_arguments(&cfg, Some(25), HOST), ["-Xms512m", "-Xmx4096m"]);
    }

    #[test]
    fn parses_java_release_major_versions() {
        use super::parse_java_release_major;

        assert_eq!(parse_java_release_major("JAVA_VERSION=\"1.8.0_402\"\n"), Some(8));
        assert_eq!(parse_java_release_major("IMPLEMENTOR=\"Eclipse Adoptium\"\nJAVA_VERSION=\"17.0.12\"\n"), Some(17));
        assert_eq!(parse_java_release_major("JAVA_VERSION=\"21.0.7\"\r\n"), Some(21));
        assert_eq!(parse_java_release_major("JAVA_VERSION=\"25\"\n"), Some(25));
        assert_eq!(parse_java_release_major("JAVA_VERSION=\"\"\n"), None);
        assert_eq!(parse_java_release_major("NO_VERSION_HERE=1\n"), None);
    }

    #[tokio::test]
    async fn quiet_library_install_checks_hashes_before_writing_and_reuses_verified_files() {
        use std::{fs, sync::Arc, time::Duration};

        use aurora::gameplay::{Gameplay, Limits};
        use sha1::{Digest, Sha1};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let root = std::env::temp_dir().join(format!("aurora-library-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let file = root.join("test.jar");
        let _cleanup = scopeguard::guard((), |_| {
            let _ = fs::remove_file(&file);
            let _ = fs::remove_dir(&root);
        });
        let mode = Gameplay::default();
        mode.set_limits(Limits {
            quiet_launcher: true,
            ..Limits::default()
        });
        let libraries = [super::GameLibraryArtifact {
            path: "test.jar".into(),
            url: format!("http://{}/test.jar", listener.local_addr().unwrap()).into(),
            size: Some(2),
            sha1: Some(hex::encode(Sha1::digest(b"ok")).into()),
        }];
        let modal = super::ModalAction::default();
        let tracker = modal.push_download_tracker("Test library".into());
        let install = || super::do_libraries_load(&client, &mode, &libraries, Arc::from(root.as_path()), &tracker);
        for body in ["no", "ok"] {
            let serve = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                while lines.next_line().await.unwrap().is_some_and(|line| !line.is_empty()) {}
                let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{body}");
                socket.write_all(reply.as_bytes()).await.unwrap();
            };
            let (result, _) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(install(), serve) })
                .await
                .unwrap();
            if body == "no" {
                assert!(matches!(result, Err(super::LoadLibrariesError::WrongHash)));
                assert!(!file.exists());
            } else {
                assert_eq!(result.unwrap()[0].1, file);
                assert_eq!(fs::read(&file).unwrap(), b"ok");
            }
        }
        drop(listener);
        assert_eq!(install().await.unwrap()[0].1, file);
    }

    #[tokio::test]
    async fn launch_download_started_before_play_paces_the_remaining_body() {
        use aurora::gameplay::{Gameplay, Limits};
        use std::{
            num::NonZeroU32,
            time::{Duration, Instant},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 512];
            stream.read(&mut req).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            for byte in [1, 2, 3] {
                stream.write_all(b"1000\r\n").await.unwrap();
                stream.write_all(&[byte; 4096]).await.unwrap();
                stream.write_all(b"\r\n").await.unwrap();
            }
            stream.write_all(b"0\r\n\r\n").await.unwrap();
        });

        let mode = Gameplay::default();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{addr}/asset.bin");
        let mut request = std::pin::pin!(super::download_bytes_with_retry(&client, &url, &mode));
        // Poll the request before enabling the cap, without allowing the server to send the body.
        assert!(futures::poll!(&mut request).is_pending());
        mode.set_limits(Limits {
            download_kbps: NonZeroU32::new(1_000),
            ..Default::default()
        });
        let start = Instant::now();
        let body = request.await.unwrap();
        assert!(start.elapsed() >= Duration::from_millis(87));
        assert_eq!(body.as_ref(), [[1; 4096], [2; 4096], [3; 4096]].concat());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn after_play_opens_no_socket_until_the_player_releases_the_queue() {
        use aurora::gameplay::{Gameplay, Limits};
        use std::{num::NonZeroU32, time::Duration};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/held.bin", listener.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mode = Gameplay::default();
        let held = Limits {
            competitive_active: true,
            pause_new_downloads: true,
            download_kbps: NonZeroU32::new(250),
            ..Default::default()
        };
        mode.set_limits(held);
        // Cancelling a benchmark must release its nested launch before the match ends.
        let benchmark = bridge::modal_action::ModalAction::default();
        let launch = benchmark.child_with_shared_progress();
        let mut cancelled =
            std::pin::pin!(launch.cancellable_download(super::download_bytes_with_retry(&client, &url, &mode,)));
        assert!(futures::poll!(&mut cancelled).is_pending());
        benchmark.request_cancel.cancel();
        assert!(matches!(futures::poll!(&mut cancelled), std::task::Poll::Ready(None)));

        let mut waiting = std::pin::pin!(super::download_bytes_with_retry(&client, &url, &mode));
        tokio::select! {
            _ = listener.accept() => panic!("network activity during the hold"),
            _ = &mut waiting => panic!("held download finished early"),
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
        mode.set_limits(Limits {
            pause_new_downloads: false,
            ..held
        });
        let respond = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut stream).lines();
            while lines.next_line().await.unwrap().is_some_and(|line| !line.is_empty()) {}
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        };
        let (body, _) = tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(waiting, respond) })
            .await
            .unwrap();
        assert_eq!(body.unwrap().as_ref(), b"ok");
    }

    #[tokio::test]
    async fn after_play_shares_one_budget_across_connections_open_before_the_match() {
        use aurora::gameplay::{Gameplay, Limits};
        use std::time::{Duration, Instant};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/open.bin", listener.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mode = Gameplay::default();
        let requests =
            futures::future::try_join_all((0..4).map(|_| super::download_bytes_with_retry(&client, &url, &mode)));
        let serve = async {
            let mut sockets = Vec::new();
            for _ in 0..4 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                while lines.next_line().await.unwrap().is_some_and(|line| !line.is_empty()) {}
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                sockets.push(socket);
            }
            let started = Instant::now();
            mode.set_limits(Limits {
                competitive_active: true,
                pause_new_downloads: true,
                download_kbps: schema::backend_config::DownloadLimit::AfterPlay.kbps(),
                ..Default::default()
            });
            for mut socket in sockets {
                socket.write_all(&[42; 4096]).await.unwrap();
            }
            started
        };
        let (files, started) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(requests, serve) })
            .await
            .unwrap();
        let elapsed = started.elapsed();
        let files = files.unwrap();
        assert_eq!(files.len(), 4);
        assert!(files.iter().all(|data| data.as_ref() == [42; 4096]));
        // 16 KiB at 250 kbps takes 524 ms. Four independent budgets would finish in 131 ms.
        assert!(
            elapsed >= Duration::from_millis(520),
            "active requests exceeded their shared cap: {elapsed:?}"
        );
        println!("Four open downloads, 16384 bytes after entering play: {elapsed:?}");
    }

    #[tokio::test]
    async fn launch_download_chooses_the_current_pool_after_waiting_and_on_retry() {
        use aurora::gameplay::{DownloadClient, Gameplay, Limits};
        use std::{num::NonZeroU32, time::Duration};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        struct Pools;
        impl DownloadClient for Pools {
            fn for_download(&self, limited: bool) -> reqwest::Client {
                reqwest::Client::builder()
                    .no_proxy()
                    .user_agent(if limited { "paced" } else { "normal" })
                    .build()
                    .unwrap()
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/asset.bin", listener.local_addr().unwrap());
        let mode = Gameplay::default();
        let limited = Limits {
            download_kbps: NonZeroU32::new(250),
            ..Default::default()
        };
        let mut busy = Some(mode.begin_download().await);
        mode.set_limits(limited);
        let mut request = std::pin::pin!(super::download_bytes_with_retry(&Pools, &url, &mode));
        tokio::select! {
            _ = listener.accept() => panic!("queued request reached the network"),
            _ = &mut request => panic!("download bypassed the queue"),
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
        mode.set_limits(Default::default());
        let server = async {
            for expected in ["normal", "paced"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                let mut agent = None;
                while let Some(line) = lines.next_line().await.unwrap() {
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("user-agent: ") {
                        agent = Some(value.to_owned());
                    }
                }
                assert_eq!(agent.as_deref(), Some(expected));
                if expected == "normal" {
                    mode.set_limits(limited);
                    drop(busy.take());
                    socket
                        .write_all(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await
                        .unwrap();
                } else {
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                        .await
                        .unwrap();
                }
            }
        };
        let (body, _) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(request, server) })
            .await
            .unwrap();
        assert_eq!(body.unwrap().as_ref(), b"ok");
    }

    #[tokio::test]
    async fn download_bytes_with_retry_recovers_from_503() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = Arc::clone(&attempts);

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 512];
                let _ = stream.read(&mut req).await;
                let attempt = server_attempts.fetch_add(1, Ordering::SeqCst);
                let resp = if attempt == 0 {
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice()
                } else {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world".as_slice()
                };
                stream.write_all(resp).await.unwrap();
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{addr}/asset.bin");
        let body = super::download_bytes_with_retry(&client, &url, &Default::default()).await.unwrap();
        assert_eq!(body.as_ref(), b"hello world");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        server.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    async fn bench_download_concurrency_loopback() {
        use futures::{StreamExt, TryStreamExt};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = vec![b'A'; 8 * 1024];
        let payload_len = payload.len();

        let server = tokio::spawn(async move {
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {payload_len}\r\nConnection: keep-alive\r\n\r\n"
            );
            let mut response = Vec::with_capacity(header.len() + payload_len);
            response.extend_from_slice(header.as_bytes());
            response.extend_from_slice(&payload);
            let response = std::sync::Arc::new(response);

            while let Ok((mut stream, _)) = listener.accept().await {
                let response = std::sync::Arc::clone(&response);
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    loop {
                        let Ok(n) = stream.read(&mut buf).await else { break };
                        if n == 0 {
                            break;
                        }
                        // Simulate realistic 8ms CDN RTT per asset request.
                        tokio::time::sleep(std::time::Duration::from_millis(8)).await;
                        if stream.write_all(&response).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let urls: Vec<String> = (0..240).map(|i| format!("http://{addr}/asset/{i}")).collect();

        // Baseline: old 8-way concurrency, default reqwest client.
        let old_client = reqwest::Client::builder().no_proxy().build().unwrap();
        let t0 = std::time::Instant::now();
        let old_total: usize = futures::stream::iter(urls.iter().cloned())
            .map(|url| {
                let c = old_client.clone();
                async move {
                    let b = c.get(url).send().await?.bytes().await?;
                    Ok::<usize, reqwest::Error>(b.len())
                }
            })
            .buffer_unordered(8)
            .try_fold(0usize, |acc, n| async move { Ok(acc + n) })
            .await
            .unwrap();
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Offer 48 concurrent jobs to the shared download budget.
        let new_client = reqwest::Client::builder()
            .no_proxy()
            .tcp_nodelay(true)
            .pool_max_idle_per_host(32)
            .build()
            .unwrap();
        let mode = aurora::gameplay::Gameplay::default();
        let download = |count| {
            futures::stream::iter(urls.iter().take(count))
                .map(|url| super::download_bytes_with_retry(&new_client, url, &mode))
                .buffer_unordered(48)
                .try_fold(0usize, |acc, bytes| async move { Ok(acc + bytes.len()) })
        };
        let t1 = std::time::Instant::now();
        let new_total = download(urls.len()).await.unwrap();
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(old_total, new_total);
        println!(
            "BENCH downloads (240x8KiB @ 8ms RTT): baseline_8way={old_ms:.1}ms shared_budget={new_ms:.1}ms speedup={:.2}x",
            old_ms / new_ms.max(0.001)
        );

        // Offer roughly one second's worth of small assets at each rate. Include request
        // latency and queueing in the measurement. A rate change starts without credit.
        use schema::backend_config::DownloadLimit::*;
        for limit in [Kbps250, Kbps500, Mbps1, Mbps2, Mbps5, Mbps10] {
            let kbps = limit.kbps().unwrap();
            let limits = aurora::gameplay::Limits {
                competitive_active: true,
                download_kbps: Some(kbps),
                ..Default::default()
            };
            mode.set_limits(limits);
            let bytes_per_second = kbps.get() as usize * 125;
            let count = bytes_per_second.div_ceil(payload_len);
            #[cfg(windows)]
            let sample = {
                let before = std::time::Instant::now();
                (before, aurora::system_activity::Counters::read())
            };
            let start = std::time::Instant::now();
            let bytes = download(count).await.unwrap();
            let elapsed = start.elapsed().as_secs_f64();
            assert_eq!(bytes, count * payload_len);
            let received = bytes as f64 / 125.0 / elapsed;
            println!("BENCH {count} assets, cap {kbps} kbps, received {received:.0} kbps");
            #[cfg(windows)]
            {
                // The system sample includes the cost of reading the counters. Bound its duration
                // by the time inside and outside both reads rather than assuming a fixed tolerance.
                let end = aurora::system_activity::Counters::read();
                let outer = sample.0.elapsed().as_secs_f64();
                let display = end.activity_since(&sample.1).content_mbps.unwrap() * 1_000.0;
                println!("BENCH Aurora downloads sample {display:.0} kbps");
                assert!((bytes as f64 / 125.0 / outer - 0.001..=received + 0.001).contains(&display));
            }
            assert!(elapsed + 0.002 >= bytes as f64 / bytes_per_second as f64);
            // Isolate sustained throughput from the round trip per small asset. Use a separate
            // connection, without a proxy, and check all received bytes outside the timed section.
            let bulk = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let fresh = aurora::gameplay::Gameplay::default();
            fresh.set_limits(limits);
            let url = format!("http://{}/bulk", bulk.local_addr().unwrap());
            let response = async {
                let (mut socket, _) = bulk.accept().await.unwrap();
                let mut request = [0; 1024];
                socket.read(&mut request).await.unwrap();
                let header =
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {bytes_per_second}\r\nConnection: close\r\n\r\n");
                socket.write_all(header.as_bytes()).await.unwrap();
                socket.write_all(&vec![0x41; bytes_per_second]).await.unwrap();
            };
            let start = std::time::Instant::now();
            let (body, _) = tokio::join!(super::download_bytes_with_retry(&new_client, &url, &fresh), response);
            let elapsed = start.elapsed().as_secs_f64();
            let body = body.unwrap();
            assert_eq!(body.len(), bytes_per_second);
            assert!(body.iter().all(|byte| *byte == 0x41));
            let received = body.len() as f64 / 125.0 / elapsed;
            println!("BENCH single file, cap {kbps} kbps, received {received:.0} kbps");
            assert!(elapsed >= 0.998);
        }
        server.abort();
    }
}

pub struct LaunchContext {
    pub launch_wrapper_path: Arc<Path>,
    pub java_path: PathBuf,
    pub natives_dir: PathBuf,
    pub libraries_dir: Arc<Path>,
    pub synced_dir: Arc<Path>,
    pub game_dir: Arc<Path>,
    pub log_configs_dir: Arc<Path>,
    pub sandbox_dir: Arc<Path>,
    pub configuration: InstanceConfiguration,
    pub assets_root: Arc<Path>,
    pub assets_index_name: String,
    pub classpath: Vec<PathBuf>,
    pub log_configuration: Option<OsString>,
    pub performance_java_major: Option<u32>,
    pub gc_tuning: Option<GcTuning>,
    pub rule_context: LaunchRuleContext,
    pub login_info: MinecraftLoginInfo,
}

impl LaunchContext {
    pub async fn launch(mut self, version_info: &MinecraftVersion, read_game_output: bool) -> std::io::Result<PandoraChild> {
        let mut wrapping_command: Vec<Cow<'static, OsStr>> = Vec::new();

        if let Some(InstanceWrapperCommandConfiguration { enabled: true, ref flags }) = self.configuration.wrapper_command {
            let split = match aurora::args::split_command_args(flags) {
                Ok(split) => split,
                Err(err) => {
                    log::warn!("Invalid wrapper command quoting ({err}); falling back to whitespace split");
                    flags.split_whitespace().map(str::to_owned).collect()
                },
            };
            for arg in split {
                wrapping_command.push(Cow::Owned(OsString::from(arg)));
            }
        }

        #[cfg(target_os = "linux")]
        if let Some(linux_wrapper) = &self.configuration.linux_wrapper {
            if linux_wrapper.use_mangohud && let Some(mangohud) = command::get_command_path("mangohud") {
                wrapping_command.push(mangohud.as_os_str().to_os_string().into());
            }
            if linux_wrapper.use_gamemode && let Some(gamemoderun) = command::get_command_path("gamemoderun") {
                wrapping_command.push(gamemoderun.as_os_str().to_os_string().into());
            }
        }

        let java_path = self.java_path.canonicalize()?;

        // Checks to make sure java is sane
        let Some(java_path_parent) = java_path.parent() else {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "java path is missing parent"));
        };
        if java_path_parent.file_name() != Some(OsStr::new("bin")) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "java parent folder must be 'bin'"));
        }
        let Some(java_path_parent_parent) = java_path_parent.parent() else {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "java bin folder is missing parent"));
        };
        if !java_path_parent_parent.join("lib").is_dir() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "java root folder must contain 'lib'"));
        }

        wrapping_command.push(self.java_path.clone().into_os_string().into());

        let mut iter = wrapping_command.iter();
        let mut command = PandoraCommand::new(iter.next().unwrap().to_os_string());
        for arg in iter {
            command.arg(arg.to_os_string());
        }

        #[cfg(target_os = "linux")]
        if std::env::var_os("DISPLAY").is_none() {
            if let Ok(unix_sockets) = File::open("/proc/net/unix") {
                use std::io::BufRead;

                let mut unix_sockets = std::io::BufReader::new(unix_sockets);

                let mut line = String::new();
                loop {
                    line.clear();
                    let Ok(read) = unix_sockets.read_line(&mut line) else {
                        break;
                    };
                    if read == 0 {
                        break;
                    }

                    if let Some((_, last)) = line.rsplit_once(['\t', '\x0C', '\r', ' ']) {
                        let last = last.trim_ascii().strip_prefix('@').unwrap_or(last);
                        if last == "/tmp/.X11-unix/X0" {
                            command.env("DISPLAY", ":0");
                            break;
                        }
                    }

                }
            }
        }

        #[cfg(target_os = "linux")] {
            if self.configuration.linux_wrapper.map(|w| w.use_discrete_gpu).unwrap_or(true) {
                if let Err(err) = linux_gpu::use_discrete_gpu(&mut command) {
                    log::error!("Error while setting up environment variables for discrete gpu: {err:?}");
                    command.env("DRI_PRIME", "1");
                }
            }
            if self.configuration.linux_wrapper.map(|w| w.disable_gl_threaded_optimizations).unwrap_or(false) {
                command.env("__GL_THREADED_OPTIMIZATIONS", "0");
            }
        }

        command.current_dir(&self.game_dir);
        command.stdin(command::PandoraStdioWriteMode::Pipe);
        if read_game_output {
            command.stdout(command::PandoraStdioReadMode::Pipe);
            command.stderr(command::PandoraStdioReadMode::Pipe);
        } else {
            command.stdout(command::PandoraStdioReadMode::Null);
            command.stderr(command::PandoraStdioReadMode::Null);
        }

        #[cfg(windows)]
        command.force_feedback(true);

        self.classpath.push(self.launch_wrapper_path.to_path_buf());

        // Force stdout/stderr to use UTF-8
        command.arg("-Dstdout.encoding=UTF-8");
        command.arg("-Dsun.stdout.encoding=UTF-8");
        command.arg("-Dstderr.encoding=UTF-8");
        command.arg("-Dsun.stderr.encoding=UTF-8");

        // This is only needed for 1.18.2 and below, but lets just add it for all versions
        if self.configuration.loader == Loader::Forge && version_info.java_version.as_ref().map_or(0, |v| v.major_version) > 8 {
            command.arg("--add-exports");
            command.arg("cpw.mods.bootstraplauncher/cpw.mods.bootstraplauncher=ALL-UNNAMED");
        }

        if let Some(arguments) = &version_info.arguments {
            self.process_arguments(&arguments.jvm, &mut |arg| {
                command.arg(arg.to_os_string());
            });
        } else {
            let mut java_library_path = OsString::new();
            java_library_path.push("-Djava.library.path=");
            java_library_path.push(self.natives_dir.as_os_str());

            command.arg(java_library_path);
            command.arg("-cp");
            command.arg(join_paths_lossy(&self.classpath));
        }

        if let Some(log_configuration) = &self.log_configuration {
            command.arg(log_configuration.to_os_string());
        }

        // Available memory can change while downloads and launch preparation are in progress.
        let host = self
            .performance_java_major
            .filter(|_| self.gc_tuning.is_some())
            .filter(|_| !aurora::performance::inherited_gc_options())
            .and_then(|_| aurora::performance::host_memory());
        let inherited_heap = aurora::performance::InheritedHeap::read();
        for argument in instance_jvm_arguments(
            &self.configuration,
            self.performance_java_major,
            host,
            self.gc_tuning,
            inherited_heap,
        ) {
            command.arg(argument);
        }

        command.arg("com.moulberry.pandora.LaunchWrapper");

        if let Some(path) = std::env::var_os("PATH") {
            let new_paths = std::env::split_paths(&path)
                .chain([self.natives_dir.clone()]);
            if let Ok(new_path_arg) = std::env::join_paths(new_paths) {
                command.env("PATH", new_path_arg);
            }
        }

        let mut child = if self.configuration.sandbox {
            #[cfg(target_os = "linux")]
            if !command::is_command_available("bwrap") {
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing 'bwrap' command for sandbox"));
            } else if !command::is_command_available("xdg-dbus-proxy") {
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing 'xdg-dbus-proxy' command for sandbox"));
            }

            let mut allow_read = vec![
                self.libraries_dir.clone(),
                self.log_configs_dir.clone(),
                self.launch_wrapper_path.clone(),
            ];

            allow_read.push(java_path_parent_parent.into());

            // Some java installations will contain symlinks to external folders (e.g. arch symlinks conf, legal and man)
            for folder in ["bin", "conf", "demo", "include", "jmods", "legal", "lib", "man"] {
                if let Ok(real_dir) =  java_path_parent_parent.join(folder).canonicalize()
                    && !real_dir.starts_with(java_path_parent_parent)
                {
                    allow_read.push(real_dir.into());
                }
            }

            command.spawn_sandboxed(PandoraSandbox {
                allow_read,
                allow_write: vec![
                    self.game_dir.clone(),
                    self.natives_dir.clone().into(),
                    self.synced_dir.clone(),
                    self.assets_root.clone(),
                ],
                is_jvm: true,
                grant_network_access: true,
                #[cfg(target_os = "linux")]
                sandbox_dir: self.sandbox_dir.clone(),
                #[cfg(windows)]
                name: Arc::from(OsStr::new("AuroraInstanceSandbox")),
                #[cfg(windows)]
                description: Arc::from(OsStr::new("Sandbox for Minecraft instances run by Aurora Launcher")),
                #[cfg(windows)]
                self_elevate_for_acl_arg: Some(PandoraArg::from(OsStr::new("--internal-set-traverse-acls"))),
                #[cfg(windows)]
                grant_winsta_writeattributes: true,
            }).await?
        } else {
            command.spawn().await?
        };

        #[cfg(windows)]
        if self.configuration.performance_mode == PerformanceMode::Performance
            && !child.process.opt_out_of_power_throttling()
        {
            log::debug!("Windows did not accept the power throttling opt-out");
        }

        let mut stdin = child.stdin.take().expect("stdin present");

        let mut stdin_arguments = String::new();

        if let Some(arguments) = &version_info.arguments {
            self.process_arguments(&arguments.game, &mut |arg| {
                stdin_arguments.push_str("arg\n");
                stdin_arguments.push_str(arg.to_string_lossy().as_ref());
                stdin_arguments.push('\n');
            });
        }
        if let Some(legacy_arguments) = &version_info.minecraft_arguments {
            for argument in legacy_arguments.split_ascii_whitespace() {
                stdin_arguments.push_str("arg\n");
                stdin_arguments.push_str(self.expand_argument(argument).to_string_lossy().as_ref());
                stdin_arguments.push('\n');
            }
        }

        if let Some(system_libraries) = self.configuration.system_libraries {
            if system_libraries.override_glfw {
                if let Some(path) = system_libraries.glfw.get_or_auto(&*AUTO_LIBRARY_PATH_GLFW) {
                    stdin_arguments.push_str("property\n");
                    stdin_arguments.push_str("org.lwjgl.glfw.libname\n");
                    stdin_arguments.push_str(&path.to_string_lossy());
                    stdin_arguments.push('\n');
                }
            }
            if system_libraries.override_openal {
                if let Some(path) = system_libraries.openal.get_or_auto(&*AUTO_LIBRARY_PATH_OPENAL) {
                    stdin_arguments.push_str("property\n");
                    stdin_arguments.push_str("org.lwjgl.openal.libname\n");
                    stdin_arguments.push_str(&path.to_string_lossy());
                    stdin_arguments.push('\n');
                }
            }
        }

        if self.configuration.window.is_some_and(|window| window.fullscreen) {
            stdin_arguments.push_str("arg\n--fullscreen\n");
        }

        stdin_arguments.push_str("launch\n");
        stdin_arguments.push_str(version_info.main_class.as_str());
        stdin_arguments.push('\n');

        stdin.write_all(stdin_arguments.as_bytes())?;
        stdin.flush()?;

        Ok(child)
    }

    fn process_arguments(&self, arguments: &[LaunchArgument], handler: &mut impl FnMut(&OsStr)) {
        for argument in arguments {
            match argument {
                LaunchArgument::Single(value) => {
                    self.process_argument(value, handler);
                },
                LaunchArgument::Ruled(ruled) => {
                    if self.rule_context.check_rules(&ruled.rules) {
                        self.process_argument(&ruled.value, handler);
                    }
                },
            }
        }
    }

    fn process_argument(&self, value: &LaunchArgumentValue, handler: &mut impl FnMut(&OsStr)) {
        match value {
            LaunchArgumentValue::Single(string) => {
                (handler)(&self.expand_argument(string));
            },
            LaunchArgumentValue::Multiple(strings) => {
                for string in strings.iter() {
                    (handler)(&self.expand_argument(string));
                }
            },
        }
    }

    fn expand_argument<'a>(&self, argument: &'a str) -> Cow<'a, OsStr> {
        let mut dollar_last = false;
        let mut builder = OsString::new();
        let mut copied_to_builder = 0;
        for (i, character) in argument.char_indices() {
            if i < copied_to_builder {
                dollar_last = false;
                continue;
            }
            if character == '$' {
                dollar_last = true;
            } else if dollar_last && character == '{' {
                dollar_last = false;
                let remaining = &argument[i..];
                if let Some(end) = remaining.find('}') {
                    let to_expand = &argument[i+1..i+end];
                    if let Some(to_expand) = ArgumentExpansionKey::from_str(to_expand) {
                        let expanded = self.resolve_expansion(to_expand);
                        builder.push(&argument[copied_to_builder..i-1]);
                        builder.push(expanded);
                        copied_to_builder = i+end+1;
                    } else {
                        log::warn!("Unsupported launch argument placeholder: {:?}", to_expand);
                    }
                }
            } else {
                dollar_last = false;
            }
        }
        if copied_to_builder > 0 {
            builder.push(&argument[copied_to_builder..]);
            return Cow::Owned(builder);
        }
        Cow::Borrowed(OsStr::new(argument))
    }

    fn resolve_expansion(&self, key: ArgumentExpansionKey) -> Cow<'_, OsStr> {
        match key {
            ArgumentExpansionKey::NativesDirectory => self.natives_dir.as_os_str().into(),
            ArgumentExpansionKey::LibrariesDirectory => self.libraries_dir.as_os_str().into(),
            ArgumentExpansionKey::ClasspathSeparator => if cfg!(unix) {
                OsStr::new(":").into()
            } else if cfg!(windows) {
                OsStr::new(";").into()
            } else {
                panic!("Unsupported platform")
            },
            ArgumentExpansionKey::LauncherName => OsStr::new("AuroraLauncher").into(),
            ArgumentExpansionKey::LauncherVersion => {
                OsStr::new(option_env!("PANDORA_RELEASE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))).into()
            },
            ArgumentExpansionKey::Classpath => join_paths_lossy(&self.classpath).into(),
            ArgumentExpansionKey::AuthPlayerName => OsStr::new(&*self.login_info.username).into(),
            ArgumentExpansionKey::VersionName => OsStr::new(&*self.configuration.minecraft_version).into(),
            ArgumentExpansionKey::GameDirectory => self.game_dir.as_os_str().into(),
            ArgumentExpansionKey::AssetsRoot => self.assets_root.as_os_str().into(),
            ArgumentExpansionKey::AssetsIndexName => OsStr::new(&self.assets_index_name).into(),
            ArgumentExpansionKey::AuthUuid => OsString::from(self.login_info.uuid.as_hyphenated().to_string()).into(),
            ArgumentExpansionKey::AuthAccessToken => OsStr::new(if let Some(access_token) = &self.login_info.access_token {
                access_token.secret()
            } else {
                "offline"
            }).into(),
            ArgumentExpansionKey::Clientid => OsStr::new("").into(), // These are just used for telemetry
            ArgumentExpansionKey::AuthXuid => OsStr::new("").into(), // These are just used for telemetry
            ArgumentExpansionKey::VersionType => OsStr::new("release").into(),
            ArgumentExpansionKey::QuickPlayPath => OsStr::new("quickPlay/log.json").into(),
            ArgumentExpansionKey::UserProperties => OsStr::new("{}").into(),
            ArgumentExpansionKey::UserType => OsStr::new("msa").into(),
            ArgumentExpansionKey::ResolutionWidth => self
                .rule_context
                .custom_resolution
                .map(|(width, _)| OsString::from(width.to_string()).into())
                .unwrap_or_else(|| OsStr::new("854").into()),
            ArgumentExpansionKey::ResolutionHeight => self
                .rule_context
                .custom_resolution
                .map(|(_, height)| OsString::from(height.to_string()).into())
                .unwrap_or_else(|| OsStr::new("480").into()),
            ArgumentExpansionKey::QuickPlaySingleplayer => {
                if let Some(QuickPlayLaunch::Singleplayer(target)) = &self.rule_context.quick_play {
                    target.into()
                } else {
                    OsStr::new("").into()
                }
            },
            ArgumentExpansionKey::QuickPlayMultiplayer => {
                if let Some(QuickPlayLaunch::Multiplayer(target)) = &self.rule_context.quick_play {
                    target.into()
                } else {
                    OsStr::new("").into()
                }
            },
            ArgumentExpansionKey::QuickPlayRealms => {
                if let Some(QuickPlayLaunch::Realms(target)) = &self.rule_context.quick_play {
                    target.into()
                } else {
                    OsStr::new("").into()
                }
            },
        }
    }
}

fn join_paths_lossy<I, T>(paths: I) -> OsString
where
    I: IntoIterator<Item = T>,
    T: AsRef<Path>,
{
    let collected: Vec<OsString> = paths.into_iter().map(|p| p.as_ref().as_os_str().to_os_string()).collect();
    match std::env::join_paths(&collected) {
        Ok(joined) => joined,
        Err(err) => {
            log::warn!("Classpath contains a path separator character ({err}); joining directly");
            let sep = if cfg!(windows) { OsStr::new(";") } else { OsStr::new(":") };
            let mut joined = OsString::new();
            for (idx, item) in collected.iter().enumerate() {
                if idx > 0 {
                    joined.push(sep);
                }
                joined.push(item);
            }
            joined
        },
    }
}

fn path_is_normal(path: impl AsRef<Path>) -> bool {
    let components = path.as_ref().components();

    for component in components {
        match component {
            std::path::Component::Prefix(_) => return false,
            std::path::Component::RootDir => return false,
            std::path::Component::CurDir => return false,
            std::path::Component::ParentDir => return false,
            std::path::Component::Normal(_) => {},
        }
    }

    true
}

fn expand_forge_argument<'a>(argument: &'a str, map: &FxHashMap<String, OsString>) -> Cow<'a, OsStr> {
    let mut builder = OsString::new();
    let mut copied_to_builder = 0;
    for (i, character) in argument.char_indices() {
        if i < copied_to_builder {
            continue;
        }
        if character == '{' {
            let remaining = &argument[i..];
            if let Some(end) = remaining.find('}') {
                let to_expand = &argument[i+1..i+end];
                if let Some(expanded) = map.get(to_expand) {
                    builder.push(&argument[copied_to_builder..i]);
                    builder.push(expanded);
                    copied_to_builder = i+end+1;
                } else {
                    log::warn!("Unsupported Forge argument placeholder: {:?}", to_expand);
                }
            }
        }
    }
    if copied_to_builder > 0 {
        builder.push(&argument[copied_to_builder..]);
        return Cow::Owned(builder);
    }
    Cow::Borrowed(OsStr::new(argument))
}
