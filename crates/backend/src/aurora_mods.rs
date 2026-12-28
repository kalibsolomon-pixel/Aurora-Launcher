//! Aurora profile creation and managed updates for Aurora Client and Ephemera.
//!
//! The `aurora` crate verifies GitHub releases. The content installer resolves and verifies Modrinth files.

use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use aurora::{
    Product,
    compat::Environment,
    conflicts::{self, ConflictKind, InstalledModEntry, ModConflict},
    discover::{Candidate, Discovery},
    download::{JarCache, VerifiedJar},
    github::ReleaseAsset,
    rollback::{self, RollbackEntry, RollbackProduct, SaveRollbackParams},
};
use bridge::{
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget},
    instance::{ContentFolder, InstanceContentID, InstanceContentSummary, InstanceID},
    message::{
        AuroraAddPreview, AuroraConflictResolution, AuroraInstalledMod, AuroraInstanceStatus, AuroraModConflict,
        AuroraProduct, AuroraRollbackInfo, AuroraUpdateReview, EmbeddedOrRaw, MessageToFrontend,
    },
    modal_action::{ModalAction, ProgressTrackerFinishType},
    safe_path::SafePath,
};
use schema::{
    content::{ContentInstallReason, ContentSource},
    loader::Loader,
    modrinth::{ModrinthLoader, ModrinthProjectVersionsRequest, ModrinthProjectVersionsResult},
};
use sha2::{Digest, Sha256};
use ustr::Ustr;

use crate::{
    BackendState,
    instance::Instance,
    metadata::{
        items::{
            FabricLoaderManifestMetadataItem, MinecraftVersionManifestMetadataItem, MinecraftVersionMetadataItem,
            ModrinthProjectVersionsMetadataItem,
        },
        manager::MetaLoadError,
    },
    mod_metadata::{ContentUpdateAction, ContentUpdateKey},
    storage::{is_reparse_or_symlink, plain_directory},
};

/// Modrinth projects for the Aurora preset.
const FABRIC_API_PROJECT: &str = "P7dR8mSH";
const ACCOUNT_SWITCHER_PROJECT: &str = "cudtvDnd";
const CACHE_PRUNE_KEEP_UNREFERENCED: usize = 4;
const CACHE_PRUNE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

impl BackendState {
    fn aurora_jar_cache(&self) -> JarCache {
        JarCache::new(self.directories.root_launcher_dir.join("aurora").join("jars"))
            .with_gameplay(self.gameplay.clone())
    }

    /// The Java major Mojang requires for a Minecraft version, which is what Pandora launches it with.
    async fn java_major_for(&self, minecraft: Ustr) -> Result<u32, String> {
        let manifest = self
            .meta
            .fetch(MinecraftVersionManifestMetadataItem)
            .await
            .map_err(|error| format!("Could not load Minecraft versions: {error}"))?;
        let link = manifest
            .versions
            .iter()
            .find(|version| version.id == minecraft)
            .ok_or_else(|| format!("Minecraft {minecraft} is not a known version"))?;
        let version = self
            .meta
            .fetch(MinecraftVersionMetadataItem(link))
            .await
            .map_err(|error| format!("Could not load Minecraft {minecraft}: {error}"))?;
        Ok(version.java_version.as_ref().map_or(8, |java| java.major_version))
    }

    /// Finds the newest verified release of `product` for the environment, showing progress on `modal_action`.
    async fn find_aurora_release(
        &self,
        product: Product,
        environment: &Environment<'_>,
        newer_than: Option<&str>,
        modal_action: &ModalAction,
    ) -> Result<Discovery, String> {
        let tracker = modal_action.push_download_tracker(format!("Finding {}", product.display_name()).into());
        tracker.set_total(1);
        let result = aurora::discover::latest_compatible(
            &self.http_client_provider.client(),
            &self.http_client_provider,
            &self.aurora_jar_cache(),
            product,
            environment,
            newer_than,
        )
        .await;
        tracker.set_count(1);
        tracker.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));
        result.map_err(|error| error.to_string())
    }

    pub async fn create_aurora_instance(
        self: &Arc<Self>,
        name: Ustr,
        minecraft: Ustr,
        include_ephemera: bool,
        icon: Option<EmbeddedOrRaw>,
        modal_action: ModalAction,
    ) {
        if let Err(error) = self
            .try_create_aurora_instance(name, minecraft, include_ephemera, icon, &modal_action)
            .await
        {
            modal_action.set_finished_with_error(error.into());
        } else {
            modal_action.set_finished();
        }
        self.send.send(MessageToFrontend::Refresh);
    }

    async fn try_create_aurora_instance(
        self: &Arc<Self>,
        name: Ustr,
        minecraft: Ustr,
        include_ephemera: bool,
        icon: Option<EmbeddedOrRaw>,
        modal_action: &ModalAction,
    ) -> Result<(), String> {
        let Some(java_major) = modal_action.cancellable_download(self.java_major_for(minecraft)).await else {
            return Ok(());
        };
        let java_major = java_major?;
        // Fabric Loader and Fabric API are left unset: Pandora launches the latest stable loader and installs the
        // newest Fabric API for this Minecraft version, both of which satisfy the products' requirements.
        let environment = Environment {
            minecraft: &minecraft,
            java_major,
            fabric_loader: None,
            fabric_api: None,
        };

        let releases = async {
            let client = self.find_aurora_release(Product::Client, &environment, None, modal_action);
            if include_ephemera {
                let ephemera = self.find_aurora_release(Product::Ephemera, &environment, None, modal_action);
                let (client, ephemera) = futures::future::join(client, ephemera).await;
                (client, Some(ephemera))
            } else {
                (client.await, None)
            }
        };
        let switcher = self.meta.fetch(ModrinthProjectVersionsMetadataItem(ModrinthProjectVersionsRequest {
            project_id: ACCOUNT_SWITCHER_PROJECT.into(),
            game_versions: Some(Arc::new([minecraft.into()])),
            loaders: Some(Arc::new([ModrinthLoader::Fabric])),
        }));
        let Some(((client_result, ephemera_result), switcher)) =
            modal_action.cancellable_download(futures::future::join(releases, switcher)).await
        else {
            return Ok(());
        };

        let client = match client_result? {
            Discovery::Found(candidate) => candidate,
            other => return Err(unavailable_message(Product::Client, &minecraft, other)),
        };

        let mut files = aurora_profile_modrinth_files(minecraft, switcher, |warning| self.send.send_warning(warning));
        files.push(managed_install(&client)?);

        let mut keep_hashes = vec![client.jar.sha256];
        if let Some(ephemera_result) = ephemera_result {
            match ephemera_result {
                Ok(Discovery::Found(ephemera)) => {
                    keep_hashes.push(ephemera.jar.sha256);
                    files.push(managed_install(&ephemera)?);
                },
                // Ephemera is optional; failing to add it never blocks the instance.
                Ok(other) => self.send.send_warning(unavailable_message(Product::Ephemera, &minecraft, other)),
                Err(error) => self.send.send_warning(format!("Ephemera was not added: {error}")),
            }
        }

        if modal_action.has_requested_cancel() {
            return Ok(());
        }
        // Prepare every required file before creating the folder.
        let content = ContentInstall {
            target: InstallTarget::NewInstance {
                name: Some(name.as_str().into()),
            },
            loader: Loader::Fabric,
            minecraft_version: minecraft,
            files: files.into(),
        };
        self.install_content_with_icon(content, modal_action.clone(), icon).await;
        self.prune_aurora_jar_cache(&keep_hashes);
        Ok(())
    }
}

pub(crate) enum UpdatePolicy {
    Reviewed(AuroraConflictResolution),
    Automatic { installed: ReleaseAsset, target: [u8; 32] },
}

/// A verified newer release for one installed Aurora Client or Ephemera JAR.
pub struct AuroraUpdate {
    pub product: Product,
    pub version: String,
    pub notes: String,
    pub asset: ReleaseAsset,
    pub fabric_loader_requirement: String,
}

impl BackendState {
    /// Checks one installed Aurora mod (recognized by its mod id, so stray copies are found too). A release that can't
    /// be reached or used is reported and treated as "not found", never failing the rest of the instance's check.
    pub(crate) async fn check_aurora_update(
        &self,
        product: Product,
        installed_version: &str,
        minecraft: Ustr,
        fabric_api: Option<&str>,
    ) -> ContentUpdateAction {
        let name = product.display_name();
        let report = |message: String| {
            if self.manual_updates.load(std::sync::atomic::Ordering::Acquire) {
                self.send.send_warning(message);
            } else {
                log::warn!("{message}");
            }
        };
        // Pandora displays mod versions with a "v" prefix; Fabric versions never start with one.
        let installed_version = installed_version.strip_prefix('v').unwrap_or(installed_version);
        let fabric_api = fabric_api.map(|version| version.strip_prefix('v').unwrap_or(version));
        let java_major = match self.java_major_for(minecraft).await {
            Ok(java_major) => java_major,
            Err(error) => {
                report(format!("Could not check {name} for updates: {error}"));
                return ContentUpdateAction::ErrorNotFound;
            },
        };
        // Fabric Loader never blocks an update: applying it raises a pinned loader that is too old.
        let environment = Environment {
            minecraft: &minecraft,
            java_major,
            fabric_loader: None,
            fabric_api,
        };
        let result = aurora::discover::latest_compatible(
            &self.http_client_provider.client(),
            &self.http_client_provider,
            &self.aurora_jar_cache(),
            product,
            &environment,
            Some(installed_version),
        )
        .await;
        match result {
            Ok(Discovery::Found(candidate)) => ContentUpdateAction::Aurora(Arc::new(AuroraUpdate {
                product,
                fabric_loader_requirement: candidate.info.requirement("fabricloader").unwrap_or("*").to_owned(),
                version: candidate.version,
                notes: candidate.notes,
                asset: candidate.asset,
            })),
            Ok(Discovery::UpToDate) => ContentUpdateAction::AlreadyUpToDate,
            Ok(Discovery::Incompatible { version, reason }) => {
                if self.manual_updates.load(std::sync::atomic::Ordering::Acquire) {
                    self.send.send_info(format!("{name} {version} is available but can't be used here: {reason}"));
                }
                ContentUpdateAction::AlreadyUpToDate
            },
            Ok(Discovery::NoRelease) => ContentUpdateAction::ErrorNotFound,
            Err(error) => {
                report(format!("Could not check {name} for updates: {error}"));
                ContentUpdateAction::ErrorNotFound
            },
        }
    }

    /// Looks up a pending Aurora update for `content` on `instance`, ensuring the instance is stopped.
    fn pending_aurora_update(
        &self,
        instance_id: InstanceID,
        content: InstanceContentID,
    ) -> Result<
        (
            Arc<AuroraUpdate>,
            InstanceContentSummary,
            Loader,
            Ustr,
            Option<Ustr>,
            Arc<Path>,
            PathBuf,
        ),
        String,
    > {
        let mut instance_state = self.instance_state.write();
        let Some(instance) = instance_state.instances.get_mut(instance_id) else {
            return Err("The instance no longer exists.".into());
        };
        if instance.is_running_or_launching() {
            return Err("Close Minecraft before updating Aurora mods.".into());
        }
        let (loader, minecraft, pinned_loader) = {
            let configuration = instance.configuration.get();
            (
                configuration.loader,
                configuration.minecraft_version,
                configuration.preferred_loader_version,
            )
        };
        let Some((summary, ContentFolder::Mods)) = instance.try_get_content(content) else {
            return Err("The selected mod is no longer present in this instance.".into());
        };
        let key = ContentUpdateKey {
            hash: summary.content_summary.hash,
            loader,
            version: minecraft,
        };
        let update = match self.mod_metadata_manager.updates.read().get(&key) {
            Some(ContentUpdateAction::Aurora(update)) => update.clone(),
            _ => return Err("No checked Aurora update is available for this mod.".into()),
        };
        Ok((
            update,
            summary.clone(),
            loader,
            minecraft,
            pinned_loader,
            instance.root_path.clone(),
            instance.dot_minecraft_path.join("mods"),
        ))
    }

    /// Inspects a pending Aurora Client or Ephemera update without mutating the instance so the user can review
    /// release notes, SHA-256 verification, loader changes and mod conflicts before applying.
    pub async fn preview_aurora_update(
        &self,
        instance_id: InstanceID,
        content_id: InstanceContentID,
    ) -> Result<AuroraUpdateReview, String> {
        let (update, summary, _loader, _minecraft, pinned_loader, _root_path, mods_dir) =
            self.pending_aurora_update(instance_id, content_id)?;

        // The JAR download and the Fabric Meta lookup are independent, so run them together
        let (jar, fabric_loader_upgrade) = tokio::try_join!(
            async {
                self.aurora_jar_cache()
                    .acquire(&self.http_client_provider, &update.asset)
                    .await
                    .map_err(|error| error.to_string())
            },
            self.planned_fabric_loader_upgrade(pinned_loader, &update.fabric_loader_requirement),
        )?;
        let path = jar.path.clone();
        let (candidate_info, installed) = self.gameplay.run_file_work(move |_| {
            let candidate_info = aurora::jar::inspect(&path).map_err(|error| error.to_string())?;
            Ok::<_, String>((candidate_info, conflicts::scan_mods_dir(&mods_dir)))
        }).await.map_err(|err| err.to_string())??;
        let all_conflicts = match update.product {
            Product::Client => conflicts::find_client_conflicts(&installed, &candidate_info),
            Product::Ephemera => conflicts::find_ephemera_conflicts(&installed, Some(&candidate_info)),
        };
        let user_conflicts: Vec<AuroraModConflict> = all_conflicts
            .into_iter()
            .filter(|conflict| conflict.kind != ConflictKind::DuplicateMod)
            .map(to_bridge_conflict)
            .collect();

        let fabric_loader_upgrade =
            fabric_loader_upgrade.map(|(from, to)| (Arc::from(from.as_str()), Arc::from(to.as_str())));

        let current_version = summary
            .content_summary
            .version_str
            .strip_prefix('v')
            .unwrap_or(&summary.content_summary.version_str);

        Ok(AuroraUpdateReview {
            product: to_bridge_product(update.product),
            content_id,
            current_version: Arc::from(current_version),
            new_version: Arc::from(update.version.as_str()),
            notes: Arc::from(update.notes.as_str()),
            sha256: Arc::from(hex::encode(jar.sha256)),
            size_bytes: jar.size,
            fabric_loader_upgrade,
            conflicts: user_conflicts,
        })
    }

    /// Applies a reviewed Aurora update transactionally: verifies the new JAR, backs up the previous JAR for rollback,
    /// swaps the file, raises a pinned Fabric Loader only after the file is installed, and prunes old cached JARs.
    pub async fn apply_aurora_update(
        self: &Arc<Self>,
        instance_id: InstanceID,
        content_id: InstanceContentID,
        conflict_resolution: AuroraConflictResolution,
        modal_action: ModalAction,
    ) {
        match self
            .try_apply_aurora_update_inner(instance_id, content_id, UpdatePolicy::Reviewed(conflict_resolution), &modal_action)
            .await
        {
            Ok(()) => modal_action.set_finished(),
            Err(error) => modal_action.set_finished_with_error(error.into()),
        }
        self.send.send(MessageToFrontend::Refresh);
    }

    pub(crate) fn has_aurora_update(&self, instance: InstanceID, content: InstanceContentID) -> bool {
        let mut state = self.instance_state.write();
        let Some(instance) = state.instances.get_mut(instance) else {
            return false;
        };
        let config = instance.configuration.get();
        let (loader, version) = (config.loader, config.minecraft_version);
        instance.try_get_content(content).is_some_and(|(summary, _)| {
            let key = ContentUpdateKey { hash: summary.content_summary.hash, loader, version };
            matches!(self.mod_metadata_manager.updates.read().get(&key), Some(ContentUpdateAction::Aurora(_)))
        })
    }

    /// The current content ID of `product`'s installed JAR that has a checked update. Content IDs change whenever the
    /// mods folder reloads, so batch updates look them up right before use.
    pub(crate) async fn pending_aurora_content(
        self: &Arc<Self>,
        instance_id: InstanceID,
        product: Product,
    ) -> Option<InstanceContentID> {
        let content = Instance::load_content(self.clone(), instance_id, ContentFolder::Mods).await?;
        let (loader, version) = {
            let mut state = self.instance_state.write();
            let config = state.instances.get_mut(instance_id)?.configuration.get();
            (config.loader, config.minecraft_version)
        };
        let updates = self.mod_metadata_manager.updates.read();
        content
            .iter()
            .find(|summary| {
                summary.content_summary.id.as_deref().and_then(Product::from_mod_id) == Some(product) && {
                    let key = ContentUpdateKey { hash: summary.content_summary.hash, loader, version };
                    matches!(updates.get(&key), Some(ContentUpdateAction::Aurora(_)))
                }
            })
            .map(|summary| summary.id)
    }

    pub(crate) async fn try_apply_aurora_update_inner(
        self: &Arc<Self>,
        instance_id: InstanceID,
        content_id: InstanceContentID,
        policy: UpdatePolicy,
        modal_action: &ModalAction,
    ) -> Result<(), String> {
        let (update, old, loader, minecraft, pinned_loader, root_path, mods_dir) =
            self.pending_aurora_update(instance_id, content_id)?;
        let tracker = modal_action.push_download_tracker(format!("Preparing {}", update.product.display_name()).into());
        let prepared = modal_action
            .cancellable_download(async {
                tokio::try_join!(
                    async {
                        self.aurora_jar_cache()
                            .acquire(&self.http_client_provider, &update.asset)
                            .await
                            .map_err(|error| error.to_string())
                    },
                    self.planned_fabric_loader_upgrade(pinned_loader, &update.fabric_loader_requirement),
                )
            })
            .await;
        tracker.set_finished(ProgressTrackerFinishType::Fast);
        let (jar, loader_upgrade) = prepared.ok_or("Update cancelled.")??;

        // Wait outside the file worker pool, then revalidate the instance under the permit.
        let maintenance = modal_action.cancellable_download(self.maintenance.clone().acquire_owned())
            .await.ok_or("Update cancelled.")?.map_err(|_| "Launcher is shutting down.")?;

        let this = self.clone();
        let cancel = modal_action.request_cancel.clone();
        self.gameplay.run_file_work(move |_| {
            if cancel.is_cancelled() {
                return Err("Update cancelled.".into());
            }
            let _maintenance = maintenance;
            let (current_update, current, current_loader, current_minecraft, current_pin, current_root, current_mods) =
                this.pending_aurora_update(instance_id, content_id)?;
            if current_update.asset.sha256 != jar.sha256 || current.path != old.path || current.enabled != old.enabled
                || current.content_summary.hash != old.content_summary.hash || current_loader != loader
                || current_minecraft != minecraft || current_pin != pinned_loader
                || current_root != root_path || current_mods != mods_dir
            {
                return Err("The instance changed while preparing the update. Review the update again.".into());
            }
            require_private_mods_dir(&root_path, &mods_dir)?;
            if this.benchmarking.lock().contains(&instance_id) {
                return Err("A benchmark is running on this instance.".into());
            }
            if old.path.parent() != Some(mods_dir.as_path())
                || !fs::symlink_metadata(&old.path).is_ok_and(|meta| meta.is_file() && !is_reparse_or_symlink(&meta))
                || !matches!(crate::fs::check_sha1_hash(&old.path, old.content_summary.hash), Ok(true))
            {
                return Err("The installed JAR changed while preparing the update. Check for updates again.".into());
            }
            let previous_file_name = old.path.file_name().and_then(|name| name.to_str())
                .ok_or("The installed mod filename is invalid.")?.to_owned();
            let updated_file_name = managed_filename(update.product, &update.version, old.enabled)?;
            let previous_version = old.content_summary.version_str.strip_prefix('v')
                .unwrap_or(&old.content_summary.version_str).to_owned();
            // Closing the last window must never cut a file swap or its rollback short.
            let vote = this.quit_coordinator.try_fork().ok_or("Aurora Launcher is closing.")?;
            let _vote = scopeguard::guard(vote, |vote| vote.set_can_quit(true));
            if let UpdatePolicy::Automatic { installed, target } = &policy {
                if !this.automatic_updates_active()
                    || aurora::rollback::skipped_version(&root_path, update.product)
                        .map_err(|error| error.to_string())?.as_ref() == Some(&update.version)
                    || *target != jar.sha256
                    || previous_file_name != managed_filename(update.product, &previous_version, old.enabled)?
                    || !matches!(aurora::bisect::load(&root_path), Ok(None))
                    || !check_jar_bytes(&old.path, installed.size, installed.sha256).unwrap_or(false)
                {
                    return Err("The installed mod could not be confirmed for automatic replacement.".into());
                }
                // Avoid creating a new restore point on every startup for a known conflict.
                if old.enabled {
                    let info = aurora::jar::inspect(&jar.path).map_err(|error| error.to_string())?;
                    let existing = conflicts::scan_mods_dir(&mods_dir);
                    require_fabric_api(update.product, &info, &existing)?;
                    if let Some(conflict) = candidate_conflicts(update.product, &existing, &info)
                        .into_iter()
                        .find(|conflict| conflict.file_name != previous_file_name)
                    {
                        return Err(format!("{} conflicts with this update. Review it in Mods.", conflict.file_name));
                    }
                }
            }
            this.create_automatic_restore_point(instance_id, aurora::restore_points::RestoreReason::BeforeAuroraUpdate)?;
            let target = mods_dir.join(&updated_file_name);
            install_verified_jar(&jar, &target)?;
            let new_file = scopeguard::guard(target, |path| remove_transaction_file(&path));
            let candidate_info = aurora::jar::inspect(&new_file).map_err(|error| error.to_string())?;
            let installed = conflicts::scan_mods_dir(&mods_dir);
            let conflicts = if old.enabled {
                require_fabric_api(update.product, &candidate_info, &installed)?;
                candidate_conflicts(update.product, &installed, &candidate_info)
            } else {
                Vec::new()
            };
            let others = conflicts.into_iter().filter(|conflict| {
                conflict.file_name != previous_file_name && conflict.file_name != updated_file_name
            });
            let mut to_disable = Vec::new();
            for conflict in others {
                match policy {
                    UpdatePolicy::Automatic { .. } => return Err(format!("{} conflicts with this update. Review it in Mods.", conflict.file_name)),
                    UpdatePolicy::Reviewed(choice) if conflict.kind == ConflictKind::DuplicateMod
                        || choice == AuroraConflictResolution::DisableConflicts => to_disable.push(conflict),
                    _ => {},
                }
            }
            let disabled = disable_conflicts(&mods_dir, to_disable)?;

            let old_staging = mods_dir.join(format!(".aurora-{}.tmp", uuid::Uuid::new_v4()));
            fs::hard_link(&old.path, &old_staging).map_err(|err| format!("Could not stage the previous JAR: {err}"))?;
            let mut old_file = scopeguard::guard((old_staging, false), |(staged, restore)| {
                if restore && let Err(err) = fs::hard_link(&staged, &old.path) {
                    log::error!("Could not restore the previous mod JAR from {}: {err}", staged.display());
                    return;
                }
                remove_transaction_file(&staged);
            });
            let prepared_backup = rollback::prepare_backup(
                &root_path,
                &old.path,
                SaveRollbackParams {
                    product: update.product,
                    previous_version: previous_version.clone(),
                    updated_to_version: update.version.clone(),
                    previous_file_name,
                    previous_enabled: old.enabled,
                    updated_file_name,
                    previous_pinned_loader: pinned_loader.map(|v| v.to_string()),
                    loader_was_changed: loader_upgrade.is_some(),
                },
            ).map_err(|err| format!("Could not save rollback backup: {err}"))?;
            // The previous rollback backup is only retired once the update can no longer fail
            let prepared_backup = scopeguard::guard(prepared_backup, |prepared| {
                if let Err(err) = prepared.abort(&root_path) {
                    log::error!("Could not restore the previous rollback manifest: {err}");
                }
            });
            fs::remove_file(&old.path).map_err(|err| format!("Could not remove the previous Aurora JAR: {err}"))?;
            old_file.1 = true;
            if let Some((from, to)) = loader_upgrade {
                this.save_fabric_loader_pin(instance_id, Some(to), Some(from))?;
            }
            old_file.1 = false;
            scopeguard::ScopeGuard::into_inner(prepared_backup).commit(&root_path);
            let _ = scopeguard::ScopeGuard::into_inner(disabled);
            let _ = scopeguard::ScopeGuard::into_inner(new_file);
            if matches!(policy, UpdatePolicy::Reviewed(_)) {
                this.send.send_success(format!(
                    "Updated {} to {}. Previous {} kept for rollback.",
                    update.product.display_name(), update.version, previous_version,
                ));
            }
            tokio::task::spawn(Instance::load_content(this.clone(), instance_id, ContentFolder::Mods));
            this.prune_aurora_jar_cache(&[jar.sha256]);
            Ok(())
        }).await.map_err(|err| err.to_string())?
    }

    /// Restores the saved previous JAR for `product` on `instance_id` after verifying its SHA-256.
    pub fn rollback_aurora_product(
        self: &Arc<Self>,
        instance_id: InstanceID,
        product: AuroraProduct,
    ) -> Result<Arc<str>, Arc<str>> {
        let _maintenance = self.maintenance.try_acquire().map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let product = from_bridge_product(product);
        let (root_path, mods_dir) = {
            let state = self.instance_state.read();
            let Some(instance) = state.instances.get(instance_id) else {
                return Err(Arc::from("The instance no longer exists."));
            };
            if instance.is_running_or_launching() {
                return Err(Arc::from(format!(
                    "Close Minecraft before rolling back {}.",
                    product.display_name()
                )));
            }
            (instance.root_path.clone(), instance.dot_minecraft_path.join("mods"))
        };

        require_private_mods_dir(&root_path, &mods_dir).map_err(Arc::<str>::from)?;
        let applied = rollback::apply_rollback(&root_path, &mods_dir, product)
            .map_err(|err| Arc::<str>::from(err.to_string()))?;

        let mut loader_note = String::new();
        if let Some(prev_loader) = applied.restore_pinned_loader {
            if let Some(instance) = self.instance_state.write().instances.get_mut(instance_id) {
                instance
                    .configuration
                    .try_modify(|configuration| configuration.preferred_loader_version = prev_loader.as_deref().map(Ustr::from))
                    .map_err(|err| Arc::<str>::from(format!("The previous JAR was restored, but the Fabric Loader pin could not be saved: {err}")))?;
                self.send.send(instance.create_modify_message());
            }
            if let Some(prev) = prev_loader {
                loader_note = format!(" Pinned Fabric Loader restored to {prev}.");
            }
        }

        tokio::task::spawn(Instance::load_content(self.clone(), instance_id, ContentFolder::Mods));
        Ok(Arc::from(format!(
            "Rolled back {} from {} to {}.{}",
            product.display_name(),
            applied.removed_version,
            applied.restored_version,
            loader_note,
        )))
    }

    /// Removes the stored rollback backup for `product` without changing installed mods.
    pub fn discard_aurora_rollback(&self, instance_id: InstanceID, product: AuroraProduct) -> Result<(), Arc<str>> {
        let _maintenance = self.maintenance.try_acquire().map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let root_path = {
            let state = self.instance_state.read();
            let Some(instance) = state.instances.get(instance_id) else {
                return Err(Arc::from("The instance no longer exists."));
            };
            instance.root_path.clone()
        };
        rollback::discard(&root_path, from_bridge_product(product))
            .map(|_| ())
            .map_err(|err| Arc::<str>::from(err.to_string()))
    }

    /// Prunes stale `.part` files and old unreferenced JARs from `aurora/jars/`, preserving any JAR referenced by
    /// pending updates, rollback backups, or `extra_keep`.
    pub(crate) fn prune_aurora_jar_cache(&self, extra_keep: &[[u8; 32]]) {
        let cache = self.aurora_jar_cache();
        let mut keep: HashSet<[u8; 32]> = extra_keep.iter().copied().collect();
        for action in self.mod_metadata_manager.updates.read().values() {
            if let ContentUpdateAction::Aurora(update) = action {
                keep.insert(update.asset.sha256);
            }
        }
        let instance_roots: Vec<Arc<Path>> = self
            .instance_state
            .read()
            .instances
            .iter()
            .map(|inst| inst.root_path.clone())
            .collect();

        self.gameplay.spawn_file_work(move || {
            for root in &instance_roots {
                if let Err(err) = std::fs::symlink_metadata(root) {
                    log::warn!(
                        "Skipping Aurora JAR cache prune because instance folder {} is unreachable: {err}",
                        root.display()
                    );
                    return;
                }
                match rollback::try_referenced_sha256s(root) {
                    Ok(shas) => keep.extend(shas),
                    Err(err) => {
                        log::warn!(
                            "Skipping Aurora JAR cache prune because rollback history for {} could not be read: {err}",
                            root.display()
                        );
                        return;
                    },
                }
            }
            let report = cache.prune(&keep, CACHE_PRUNE_KEEP_UNREFERENCED, CACHE_PRUNE_MAX_AGE);
            if report.removed_files > 0 {
                log::info!(
                    "Pruned {} old Aurora JAR cache file(s) ({} bytes freed)",
                    report.removed_files,
                    report.freed_bytes
                );
            }
        });
    }

    async fn planned_fabric_loader_upgrade(
        &self,
        pinned: Option<Ustr>,
        requirement: &str,
    ) -> Result<Option<(Ustr, Ustr)>, String> {
        let fits = |version: &str| aurora::versions::satisfies(version, requirement).unwrap_or(false);
        let Some(pinned) = pinned.filter(|pinned| !fits(pinned)) else {
            return Ok(None);
        };
        let manifest = self
            .meta
            .fetch(FabricLoaderManifestMetadataItem)
            .await
            .map_err(|error| format!("Could not load Fabric Loader versions: {error}"))?;
        let loader = manifest
            .0
            .iter()
            .find(|loader| {
                loader.stable && fits(&loader.version)
                    && aurora::versions::compare(&loader.version, &pinned) == Some(std::cmp::Ordering::Greater)
            })
            .ok_or_else(|| format!("No newer stable Fabric Loader satisfies {requirement}"))?
            .version;
        Ok(Some((pinned, loader)))
    }

    fn save_fabric_loader_pin(
        &self,
        id: InstanceID,
        loader: Option<Ustr>,
        expected_previous: Option<Ustr>,
    ) -> Result<(), String> {
        let mut state = self.instance_state.write();
        let instance = state.instances.get_mut(id).ok_or("The instance no longer exists.")?;
        if instance.configuration.get().preferred_loader_version != expected_previous {
            return Err("The Fabric Loader pin changed during the operation.".into());
        }
        instance.configuration.try_modify(|config| config.preferred_loader_version = loader)
            .map_err(|err| format!("Could not save the Fabric Loader pin: {err}"))?;
        self.send.send(instance.create_modify_message());
        Ok(())
    }

    /// Read-only inspection of Aurora Client, Ephemera, rollback backups, and any active conflicts in an instance's
    /// `mods/` folder.
    pub fn get_aurora_instance_status(&self, instance_id: InstanceID) -> Option<AuroraInstanceStatus> {
        let (is_fabric, root_path, mods_dir) = {
            let mut instance_state = self.instance_state.write();
            let instance = instance_state.instances.get_mut(instance_id)?;
            (
                instance.configuration.get().loader == Loader::Fabric,
                instance.root_path.clone(),
                instance.dot_minecraft_path.join("mods"),
            )
        };
        let installed = conflicts::scan_mods_dir(&mods_dir);
        let renderer_conflicts = conflicts::conflicting_renderer_mods(&installed)
            .into_iter()
            .map(to_bridge_conflict)
            .collect();
        let (active_ephemera, active_breaks) = conflicts::find_active_conflicts(&installed);
        let rollbacks = rollback::load(&root_path).unwrap_or_default();
        let client_rollback = rollbacks
            .iter()
            .find(|e| e.product == RollbackProduct::Client)
            .map(to_bridge_rollback);
        let ephemera_rollback = rollbacks
            .iter()
            .find(|e| e.product == RollbackProduct::Ephemera)
            .map(to_bridge_rollback);

        Some(AuroraInstanceStatus {
            is_fabric,
            client_installed: find_installed_product(&installed, Product::Client),
            ephemera_installed: find_installed_product(&installed, Product::Ephemera),
            client_rollback,
            ephemera_rollback,
            renderer_conflicts,
            active_ephemera_conflicts: active_ephemera.into_iter().map(to_bridge_conflict).collect(),
            active_client_breaks: active_breaks.into_iter().map(to_bridge_conflict).collect(),
        })
    }

    /// Discovers and SHA-256-verifies the newest compatible release of `product` for an existing Fabric instance, and
    /// reports any conflicts with currently enabled mods without modifying the instance.
    pub async fn preview_add_aurora_product(
        &self,
        instance_id: InstanceID,
        product: AuroraProduct,
    ) -> Result<AuroraAddPreview, String> {
        let product = from_bridge_product(product);
        let (minecraft, pinned_loader, mods_dir) = self.require_stopped_fabric_instance(instance_id, product)?;
        let mods = mods_dir.clone();
        let installed = self.gameplay.run_file_work(move |_| conflicts::scan_mods_dir(&mods))
            .await.map_err(|err| err.to_string())?;
        let installed_fabric_api = conflicts::installed_fabric_api_version(&installed);
        let java_major = self.java_major_for(minecraft).await?;
        let environment = Environment {
            minecraft: &minecraft,
            java_major,
            fabric_loader: None,
            fabric_api: installed_fabric_api,
        };
        let discovery = aurora::discover::latest_compatible(
            &self.http_client_provider.client(),
            &self.http_client_provider,
            &self.aurora_jar_cache(),
            product,
            &environment,
            None,
        )
        .await
        .map_err(|error| error.to_string())?;
        let candidate = match discovery {
            Discovery::Found(candidate) => candidate,
            other => return Err(unavailable_message(product, &minecraft, other)),
        };

        let all_conflicts = match product {
            Product::Client => conflicts::find_client_conflicts(&installed, &candidate.info),
            Product::Ephemera => conflicts::find_ephemera_conflicts(&installed, Some(&candidate.info)),
        };
        let user_conflicts: Vec<AuroraModConflict> = all_conflicts
            .into_iter()
            .filter(|conflict| conflict.kind != ConflictKind::DuplicateMod)
            .map(to_bridge_conflict)
            .collect();

        let loader_requirement = candidate.info.requirement("fabricloader").unwrap_or("*");
        let fabric_loader_upgrade = self
            .planned_fabric_loader_upgrade(pinned_loader, loader_requirement)
            .await?
            .map(|(from, to)| (Arc::from(from.as_str()), Arc::from(to.as_str())));

        Ok(AuroraAddPreview {
            product: to_bridge_product(product),
            version: Arc::from(candidate.version.as_str()),
            conflicts: user_conflicts,
            will_install_fabric_api: product == Product::Client && installed_fabric_api.is_none(),
            fabric_loader_upgrade,
        })
    }

    /// Adds Aurora Client or Ephemera to an existing Fabric instance. The release JAR is downloaded and SHA-256
    /// verified before any existing mod file is touched.
    pub async fn add_aurora_product(
        self: &Arc<Self>,
        instance_id: InstanceID,
        product: AuroraProduct,
        conflict_resolution: AuroraConflictResolution,
        modal_action: ModalAction,
    ) {
        if let Err(error) = self
            .try_add_aurora_product(instance_id, from_bridge_product(product), conflict_resolution, &modal_action)
            .await
        {
            modal_action.set_finished_with_error(error.into());
        } else {
            modal_action.set_finished();
        }
        self.send.send(MessageToFrontend::Refresh);
    }

    async fn try_add_aurora_product(
        self: &Arc<Self>,
        instance_id: InstanceID,
        product: Product,
        conflict_resolution: AuroraConflictResolution,
        modal_action: &ModalAction,
    ) -> Result<(), String> {
        let (minecraft, _, mods_dir) = self.require_stopped_fabric_instance(instance_id, product)?;
        let mods = mods_dir.clone();
        let installed = self.gameplay.run_file_work(move |_| conflicts::scan_mods_dir(&mods))
            .await.map_err(|err| err.to_string())?;
        let installed_fabric_api = conflicts::installed_fabric_api_version(&installed);
        let java_major = self.java_major_for(minecraft).await?;
        let environment = Environment {
            minecraft: &minecraft,
            java_major,
            fabric_loader: None,
            fabric_api: installed_fabric_api,
        };

        // Acquire and SHA-256 verify the release JAR before touching any existing mod.
        let release = self.find_aurora_release(product, &environment, None, modal_action);
        let Some(discovery) = modal_action.cancellable_download(release).await else {
            return Ok(());
        };
        let candidate = match discovery? {
            Discovery::Found(candidate) => candidate,
            other => return Err(unavailable_message(product, &minecraft, other)),
        };

        let (_, pinned_loader, _) = self.require_stopped_fabric_instance(instance_id, product)?;
        let loader_upgrade = self.planned_fabric_loader_upgrade(
            pinned_loader, candidate.info.requirement("fabricloader").unwrap_or("*"),
        ).await?;
        let fabric_api = if product == Product::Client && installed_fabric_api.is_none() {
            let dependency = self.prepare_mod_dependency(instance_id, minecraft, fabric_api_install(), modal_action);
            let Some(file) = modal_action.cancellable_download(dependency).await else {
                return Ok(());
            };
            Some(file?)
        } else {
            None
        };
        let this = self.clone();
        let cancel = modal_action.request_cancel.clone();
        self.gameplay.run_file_work(move |_| {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let _maintenance = this.maintenance.try_acquire().map_err(|_| "Another maintenance operation is active.")?;
            let (current_mc, current_pin, current_mods) = this.require_stopped_fabric_instance(instance_id, product)?;
            if current_mc != minecraft || current_pin != pinned_loader || current_mods != mods_dir {
                return Err("The instance changed while preparing the installation. Review the installation again.".into());
            }
            let root = this.instance_state.read().instances.get(instance_id)
                .ok_or("The instance no longer exists.")?.root_path.clone();
            require_private_mods_dir(&root, &mods_dir)?;
            let installed = conflicts::scan_mods_dir(&mods_dir);
            let dependency = if product == Product::Client && conflicts::installed_fabric_api_version(&installed).is_none() {
                let (source, file_name, hash) = fabric_api.ok_or("Fabric API was removed while preparing the installation.")?;
                let target = mods_dir.join(file_name);
                install_checked_file(&source, &target, |staged| crate::fs::check_sha1_hash(staged, hash))?;
                Some(scopeguard::guard(target, |path| remove_transaction_file(&path)))
            } else {
                None
            };
            let refreshed;
            let installed = if dependency.is_some() {
                refreshed = conflicts::scan_mods_dir(&mods_dir);
                &refreshed
            } else {
                &installed
            };
            require_fabric_api(product, &candidate.info, installed)?;
            let name = managed_filename(product, &candidate.version, true)?;
            let target = mods_dir.join(name);
            install_verified_jar(&candidate.jar, &target)?;
            let new_file = scopeguard::guard(target, |path| remove_transaction_file(&path));
            let conflicts = candidate_conflicts(product, installed, &candidate.info);
            let disabled = disable_conflicts(&mods_dir, conflicts.into_iter().filter(|conflict| {
                conflict.kind == ConflictKind::DuplicateMod || conflict_resolution == AuroraConflictResolution::DisableConflicts
            }))?;

            if let Some((from, to)) = loader_upgrade {
                this.save_fabric_loader_pin(instance_id, Some(to), Some(from))?;
            }
            let names = join_unique_names(disabled.iter().map(|conflict| conflict.display_name.as_str()));
            let _ = scopeguard::ScopeGuard::into_inner(disabled);
            let _ = scopeguard::ScopeGuard::into_inner(new_file);
            if let Some(dependency) = dependency {
                let _ = scopeguard::ScopeGuard::into_inner(dependency);
            }
            let summary = if names.is_empty() {
                format!("Added {} {}.", product.display_name(), candidate.version)
            } else {
                format!("Added {} {}. Disabled conflicting mods: {names}.", product.display_name(), candidate.version)
            };
            this.send.send_success(summary);
            tokio::task::spawn(Instance::load_content(this.clone(), instance_id, ContentFolder::Mods));
            this.prune_aurora_jar_cache(&[candidate.jar.sha256]);
            Ok(())
        }).await.map_err(|err| err.to_string())?
    }

    fn require_stopped_fabric_instance(
        &self,
        instance_id: InstanceID,
        product: Product,
    ) -> Result<(Ustr, Option<Ustr>, PathBuf), String> {
        let mut instance_state = self.instance_state.write();
        let Some(instance) = instance_state.instances.get_mut(instance_id) else {
            return Err("The instance no longer exists".into());
        };
        if instance.is_running_or_launching() {
            return Err(format!("Close Minecraft before adding {}", product.display_name()));
        }
        let configuration = instance.configuration.get();
        if configuration.loader != Loader::Fabric {
            return Err(format!("{} requires a Fabric instance", product.display_name()));
        }
        Ok((
            configuration.minecraft_version,
            configuration.preferred_loader_version,
            instance.dot_minecraft_path.join("mods"),
        ))
    }

    /// Enables or disables mods in an instance's `mods/` folder by exact file name, warning on active Aurora conflicts.
    pub fn set_mods_enabled_by_filename(&self, instance_id: InstanceID, file_names: &[Arc<str>], enabled: bool) {
        let changes: Vec<(Arc<str>, bool)> = file_names.iter().map(|name| (name.clone(), enabled)).collect();
        self.set_mods_enabled(instance_id, &changes);
    }

    /// Applies several enable/disable changes as one operation, in order, under one maintenance permit.
    pub fn set_mods_enabled(&self, instance_id: InstanceID, changes: &[(Arc<str>, bool)]) {
        let Ok(_maintenance) = self.maintenance.try_acquire() else {
            self.send.send_warning("Another maintenance operation is active.");
            return;
        };
        let mods_dir = {
            let instance_state = self.instance_state.read();
            let Some(instance) = instance_state.instances.get(instance_id) else {
                return;
            };
            if instance.is_running_or_launching() {
                self.send.send_warning("Cannot modify mods folder while instance is running");
                return;
            }
            instance.dot_minecraft_path.join("mods")
        };

        let mut changed_names = Vec::new();
        for (name, enabled) in changes {
            let enabled = *enabled;
            match set_mod_enabled_in_dir(&mods_dir, name, enabled) {
                Ok(true) => {
                    if enabled {
                        changed_names.push(strip_disabled_suffix(name).unwrap_or(name.as_ref()).to_owned());
                    }
                },
                Ok(false) => {},
                Err(error) => {
                    self.send.send_warning(error);
                },
            }
        }

        if !changed_names.is_empty() {
            self.warn_post_enable_aurora_conflicts(&mods_dir, &changed_names);
        }
    }

    /// Runs after `install_content` writes files into an instance's `mods/` folder.
    ///
    /// Automatically disables Ephemera (`.disabled`, never deleted) when the user installs a conflicting renderer mod
    /// (`sodium`, `iris`, `vulkanmod`, `nvidium`), and warns about any remaining Ephemera or Aurora Client `breaks`
    /// conflicts involving the newly installed files.
    pub(crate) fn handle_post_install_aurora_conflicts(&self, mods_dir: &Path, installed_paths: &[PathBuf]) {
        let newly_installed: Vec<String> = installed_paths
            .iter()
            .filter_map(|path| path.file_name().and_then(|name| name.to_str()).map(str::to_owned))
            .collect();
        if newly_installed.is_empty() {
            return;
        }
        let installed = conflicts::scan_mods_dir(mods_dir);
        let actions = plan_post_install_conflicts(&installed, &newly_installed);
        for (ephemera_file, renderer_names) in actions.auto_disable_ephemera {
            match set_mod_enabled_in_dir(mods_dir, &ephemera_file, false) {
                Ok(true) => {
                    self.send.send_warning(format!(
                        "Ephemera was disabled because {renderer_names} was installed (both replace Minecraft's renderer). You can re-enable Ephemera in Mods."
                    ));
                },
                Ok(false) => {},
                Err(error) => {
                    log::warn!("Could not auto-disable Ephemera ({ephemera_file}): {error}");
                    self.send.send_warning(format!(
                        "{renderer_names} conflicts with Ephemera — disable one before launching."
                    ));
                },
            }
        }
        for warning in actions.warnings {
            self.send.send_warning(warning);
        }
    }

    /// Warns when enabling mods in `mods/` creates an active Ephemera renderer conflict or Aurora Client `breaks`
    /// conflict involving one of `newly_enabled_names`.
    pub(crate) fn warn_post_enable_aurora_conflicts(&self, mods_dir: &Path, newly_enabled_names: &[String]) {
        if newly_enabled_names.is_empty() {
            return;
        }
        let installed = conflicts::scan_mods_dir(mods_dir);
        for warning in post_enable_conflict_warnings(&installed, newly_enabled_names) {
            self.send.send_warning(warning);
        }
    }
}

struct PostInstallConflictActions {
    /// `(ephemera_file_name, renderer_display_names)` to rename to `.disabled`.
    auto_disable_ephemera: Vec<(String, String)>,
    warnings: Vec<String>,
}

fn plan_post_install_conflicts(
    installed: &[InstalledModEntry],
    newly_installed_names: &[String],
) -> PostInstallConflictActions {
    let is_new =
        |file_name: &str| newly_installed_names.iter().any(|candidate| candidate.eq_ignore_ascii_case(file_name));

    let mut actions = PostInstallConflictActions {
        auto_disable_ephemera: Vec::new(),
        warnings: Vec::new(),
    };

    let (ephemera_conflicts, client_breaks) = conflicts::find_active_conflicts(installed);
    let new_ephemera_installed = installed
        .iter()
        .any(|entry| entry.enabled && entry.info.id == Product::Ephemera.mod_id() && is_new(&entry.file_name));

    let newly_installed_renderers: Vec<&ModConflict> = ephemera_conflicts
        .iter()
        .filter(|conflict| conflict.kind == ConflictKind::RendererConflict && is_new(&conflict.file_name))
        .collect();

    if !newly_installed_renderers.is_empty() && !new_ephemera_installed {
        let renderer_names = join_unique_names(newly_installed_renderers.iter().map(|c| c.display_name.as_str()));
        for entry in installed
            .iter()
            .filter(|entry| entry.enabled && entry.info.id == Product::Ephemera.mod_id())
        {
            actions.auto_disable_ephemera.push((entry.file_name.clone(), renderer_names.clone()));
        }
    } else if !ephemera_conflicts.is_empty()
        && (new_ephemera_installed || ephemera_conflicts.iter().any(|c| is_new(&c.file_name)))
    {
        let names = join_unique_names(ephemera_conflicts.iter().map(|c| c.display_name.as_str()));
        actions.warnings.push(format!(
            "Ephemera conflicts with {names} — running two renderers crashes Minecraft. Disable one before launching."
        ));
    }

    let new_client_installed = installed
        .iter()
        .any(|entry| entry.enabled && entry.info.id == Product::Client.mod_id() && is_new(&entry.file_name));
    let relevant_breaks: Vec<&ModConflict> = if new_client_installed {
        client_breaks.iter().collect()
    } else {
        client_breaks.iter().filter(|c| is_new(&c.file_name)).collect()
    };
    if !relevant_breaks.is_empty() {
        let reasons = relevant_breaks.iter().map(|c| c.reason.as_str()).collect::<Vec<_>>().join("; ");
        actions.warnings.push(format!(
            "Aurora Client conflict: {reasons}. Disable the conflicting mod before launching."
        ));
    }

    actions
}

fn post_enable_conflict_warnings(installed: &[InstalledModEntry], newly_enabled_names: &[String]) -> Vec<String> {
    let is_new =
        |file_name: &str| newly_enabled_names.iter().any(|candidate| candidate.eq_ignore_ascii_case(file_name));

    let mut warnings = Vec::new();
    let (ephemera_conflicts, client_breaks) = conflicts::find_active_conflicts(installed);

    let ephemera_enabled = installed
        .iter()
        .any(|entry| entry.enabled && entry.info.id == Product::Ephemera.mod_id() && is_new(&entry.file_name));
    if !ephemera_conflicts.is_empty() && (ephemera_enabled || ephemera_conflicts.iter().any(|c| is_new(&c.file_name))) {
        let names = join_unique_names(ephemera_conflicts.iter().map(|c| c.display_name.as_str()));
        warnings.push(format!(
            "Ephemera conflicts with {names} — running two renderers crashes Minecraft. Disable one before launching."
        ));
    }

    let client_enabled = installed
        .iter()
        .any(|entry| entry.enabled && entry.info.id == Product::Client.mod_id() && is_new(&entry.file_name));
    let relevant_breaks: Vec<&ModConflict> = if client_enabled {
        client_breaks.iter().collect()
    } else {
        client_breaks.iter().filter(|c| is_new(&c.file_name)).collect()
    };
    if !relevant_breaks.is_empty() {
        let reasons = relevant_breaks.iter().map(|c| c.reason.as_str()).collect::<Vec<_>>().join("; ");
        warnings.push(format!(
            "Aurora Client conflict: {reasons}. Disable the conflicting mod before launching."
        ));
    }

    warnings
}

fn join_unique_names<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let mut unique = Vec::new();
    for name in names {
        if !unique.contains(&name) {
            unique.push(name);
        }
    }
    unique.join(", ")
}

fn find_installed_product(installed: &[InstalledModEntry], product: Product) -> Option<AuroraInstalledMod> {
    let mod_id = product.mod_id();
    let best = installed
        .iter()
        .filter(|entry| entry.info.id == mod_id)
        .max_by_key(|entry| entry.enabled)?;
    Some(AuroraInstalledMod {
        version: Arc::from(best.info.version.as_str()),
        file_name: Arc::from(best.file_name.as_str()),
        enabled: best.enabled,
    })
}

fn to_bridge_conflict(conflict: ModConflict) -> AuroraModConflict {
    AuroraModConflict {
        file_name: Arc::from(conflict.file_name.as_str()),
        mod_id: Arc::from(conflict.mod_id.as_str()),
        display_name: Arc::from(conflict.display_name.as_str()),
        reason: Arc::from(conflict.reason.as_str()),
        is_renderer_conflict: conflict.kind == ConflictKind::RendererConflict,
        is_declared_break: conflict.kind == ConflictKind::DeclaredBreak,
    }
}

fn to_bridge_rollback(entry: &RollbackEntry) -> AuroraRollbackInfo {
    AuroraRollbackInfo {
        product: to_bridge_product(entry.product.into()),
        previous_version: Arc::from(entry.previous_version.as_str()),
        updated_to_version: Arc::from(entry.updated_to_version.as_str()),
        previous_pinned_loader: if entry.loader_was_changed {
            entry.previous_pinned_loader.as_deref().map(Arc::from)
        } else {
            None
        },
    }
}

fn from_bridge_product(product: AuroraProduct) -> Product {
    match product {
        AuroraProduct::Client => Product::Client,
        AuroraProduct::Ephemera => Product::Ephemera,
    }
}

fn to_bridge_product(product: Product) -> AuroraProduct {
    match product {
        Product::Client => AuroraProduct::Client,
        Product::Ephemera => AuroraProduct::Ephemera,
    }
}

pub(crate) fn strip_disabled_suffix(file_name: &str) -> Option<&str> {
    const SUFFIX: &str = ".disabled";
    let (prefix, suffix) = file_name.split_at_checked(file_name.len().checked_sub(SUFFIX.len())?)?;
    (!prefix.is_empty() && suffix.eq_ignore_ascii_case(SUFFIX)).then_some(prefix)
}

/// Safely renames one regular mod file inside `mods_dir` between `<name>` and `<name>.disabled`.
/// Refuses path traversal, symlinks, reparse points, and overwriting an existing target file.
pub(crate) fn set_mod_enabled_in_dir(mods_dir: &Path, file_name: &str, enabled: bool) -> Result<bool, String> {
    let base = strip_disabled_suffix(file_name).unwrap_or(file_name);
    let safe_name = SafePath::new(file_name).is_some_and(|path| path.file_name() == Some(file_name));
    if !safe_name || !base.to_ascii_lowercase().ends_with(".jar") || !plain_directory(mods_dir) {
        return Err(format!("Refused to modify unsafe mod path '{file_name}'"));
    }
    let source = mods_dir.join(file_name);
    if !fs::symlink_metadata(&source).is_ok_and(|meta| meta.is_file() && !is_reparse_or_symlink(&meta)) {
        return Err(format!("Refused to modify non-regular file '{file_name}'"));
    }

    let target_name = if enabled {
        let Some(stripped) = strip_disabled_suffix(file_name) else {
            return Ok(false);
        };
        stripped.to_owned()
    } else {
        if strip_disabled_suffix(file_name).is_some() {
            return Ok(false);
        }
        format!("{file_name}.disabled")
    };
    let target = mods_dir.join(&target_name);
    fs::hard_link(&source, &target).map_err(|error| format!("Could not rename '{file_name}': {error}"))?;
    if let Err(error) = fs::remove_file(&source) {
        remove_transaction_file(&target);
        return Err(format!("Could not rename '{file_name}': {error}"));
    }
    Ok(true)
}

/// Renames one non-mod content entry (resource pack, shader pack, ...) between `<name>` and
/// `<name>.disabled`, matching the suffix case-insensitively. Refuses to replace an existing
/// entry with the target name. Returns `Ok(false)` when the entry already has the requested state.
pub(crate) fn set_content_enabled_at(path: &Path, enabled: bool) -> Result<bool, String> {
    let (Some(dir), Some(file_name)) = (path.parent(), path.file_name().and_then(|name| name.to_str())) else {
        return Err(format!("Refused to modify unsupported content path {path:?}"));
    };
    let target_name = match (strip_disabled_suffix(file_name), enabled) {
        (Some(stripped), true) => stripped.to_owned(),
        (None, false) => format!("{file_name}.disabled"),
        _ => return Ok(false),
    };
    let target = dir.join(&target_name);
    match fs::symlink_metadata(&target) {
        Ok(_) => return Err(format!("Could not change content status: '{target_name}' already exists")),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {},
        Err(err) => return Err(format!("Could not change content status: {err}")),
    }
    fs::rename(path, &target).map_err(|err| format!("Could not change content status: {err}"))?;
    Ok(true)
}

fn require_private_mods_dir(root: &Path, mods_dir: &Path) -> Result<(), String> {
    let dot_mc = root.join(".minecraft");
    if mods_dir != dot_mc.join("mods") || !plain_directory(root) {
        return Err("The instance's mods folder is outside its private game directory.".into());
    }
    for dir in [dot_mc.as_path(), mods_dir] {
        match fs::create_dir(dir) {
            Ok(()) => {},
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && plain_directory(dir) => {},
            Err(err) => return Err(format!("Could not use the instance's private mods folder: {err}")),
        }
    }
    Ok(())
}

pub(crate) fn managed_filename(product: Product, version: &str, enabled: bool) -> Result<String, String> {
    let suffix = if enabled { ".jar" } else { ".jar.disabled" };
    let name = format!("{}-{version}{suffix}", product.mod_id());
    if !SafePath::new(&name).is_some_and(|path| path.file_name() == Some(name.as_str())) {
        return Err("The managed mod filename is invalid.".into());
    }
    Ok(name)
}

fn require_fabric_api(product: Product, info: &aurora::jar::ModInfo, installed: &[InstalledModEntry]) -> Result<(), String> {
    if let Some(predicate) = info.requirement("fabric-api").or_else(|| info.requirement("fabric"))
        && !conflicts::installed_fabric_api_version(installed).is_some_and(|version| {
            aurora::versions::satisfies(version, predicate).unwrap_or(false)
        })
    {
        return Err(format!("{} needs Fabric API {predicate}.", product.display_name()));
    }
    Ok(())
}

fn candidate_conflicts(product: Product, installed: &[InstalledModEntry], info: &aurora::jar::ModInfo) -> Vec<ModConflict> {
    match product {
        Product::Client => conflicts::find_client_conflicts(installed, info),
        Product::Ephemera => conflicts::find_ephemera_conflicts(installed, Some(info)),
    }
}

fn disable_conflicts(
    mods_dir: &Path,
    conflicts: impl IntoIterator<Item = ModConflict>,
) -> Result<scopeguard::ScopeGuard<Vec<ModConflict>, impl FnOnce(Vec<ModConflict>) + '_>, String> {
    let mut disabled = scopeguard::guard(Vec::<ModConflict>::new(), |disabled| {
        for conflict in disabled.into_iter().rev() {
            if let Err(err) = set_mod_enabled_in_dir(mods_dir, &format!("{}.disabled", conflict.file_name), true) {
                log::error!("Could not restore a disabled mod after installation failed: {err}");
            }
        }
    });
    for conflict in conflicts {
        if !disabled.iter().any(|prior| prior.file_name == conflict.file_name)
            && set_mod_enabled_in_dir(mods_dir, &conflict.file_name, false)?
        {
            disabled.push(conflict);
        }
    }
    Ok(disabled)
}

fn install_verified_jar(jar: &VerifiedJar, target: &Path) -> Result<(), String> {
    install_checked_file(&jar.path, target, |path| check_jar_bytes(path, jar.size, jar.sha256))
}

fn check_jar_bytes(path: &Path, expected_size: u64, expected_digest: [u8; 32]) -> io::Result<bool> {
    let mut input = File::open(path)?;
    let mut hasher = Sha256::new();
    let size = io::copy(&mut input, &mut hasher)?;
    Ok(size == expected_size && <[u8; 32]>::from(hasher.finalize()) == expected_digest)
}

fn install_checked_file(source: &Path, target: &Path, verify: impl FnOnce(&Path) -> io::Result<bool>) -> Result<(), String> {
    let staging = target.with_file_name(format!(".aurora-{}.tmp", uuid::Uuid::new_v4()));
    let mut input = File::open(source).map_err(|err| format!("Could not read the verified download: {err}"))?;
    let mut output = File::create_new(&staging).map_err(|err| format!("Could not stage the mod: {err}"))?;
    let staging = scopeguard::guard(staging, |path| remove_transaction_file(&path));
    let result = io::copy(&mut input, &mut output).and_then(|_| output.sync_all());
    drop(output);
    result.map_err(|err| format!("Could not stage the mod: {err}"))?;
    if !verify(&staging).map_err(|err| format!("Could not verify the staged mod: {err}"))? {
        return Err("The staged mod failed its integrity check.".into());
    }
    fs::hard_link(&*staging, target).map_err(|err| format!("Could not activate the mod without overwriting an existing file: {err}"))
}

fn remove_transaction_file(path: &Path) {
    if let Err(err) = fs::remove_file(path) {
        log::error!("Could not remove transaction file '{}': {err}", path.display());
    }
}

fn aurora_profile_modrinth_files(
    minecraft: Ustr,
    switcher: Result<Arc<ModrinthProjectVersionsResult>, MetaLoadError>,
    warn: impl FnOnce(String),
) -> Vec<ContentInstallFile> {
    let mut files = vec![fabric_api_install()];
    // Pin an exact match so the installer never falls back to another loader or Minecraft version.
    let versions = match switcher {
        Ok(versions) => versions,
        Err(error) => {
            warn(format!(
                "Could not check In-Game Account Switcher for Minecraft {minecraft}. Skipping it. {error}"
            ));
            return files;
        },
    };
    let Some(version) = versions.0.iter().find(|version| {
        version.project_id.as_ref() == ACCOUNT_SWITCHER_PROJECT
            && version.game_versions.as_ref().is_some_and(|games| games.contains(&minecraft))
            && version.loaders.as_ref().is_some_and(|loaders| loaders.contains(&ModrinthLoader::Fabric))
    }) else {
        warn(format!(
            "In-Game Account Switcher was skipped. No Fabric build supports Minecraft {minecraft}."
        ));
        return files;
    };
    files.push(modrinth_install(
        ACCOUNT_SWITCHER_PROJECT,
        Some(version.id.clone()),
        ContentInstallPath::Safe(SafePath::new("mods/in-game-account-switcher.jar").unwrap()),
        ContentInstallReason::Standalone,
    ));
    files
}

fn fabric_api_install() -> ContentInstallFile {
    modrinth_install(FABRIC_API_PROJECT, None, ContentInstallPath::Automatic, ContentInstallReason::Dependency)
}

fn modrinth_install(
    project_id: &str,
    version_id: Option<Arc<str>>,
    path: ContentInstallPath,
    reason: ContentInstallReason,
) -> ContentInstallFile {
    let project_id: Arc<str> = project_id.into();
    ContentInstallFile {
        replace_old: None,
        path,
        download: ContentDownload::Modrinth {
            project_id: project_id.clone(),
            version_id,
            // Aurora Client and In-Game Account Switcher share the explicit Fabric API install.
            install_dependencies: false,
        },
        content_source: ContentSource::ModrinthProject { project_id },
        reason,
    }
}

/// Installs a verified JAR as `mods/<mod id>-<version>.jar`; the name comes from the validated release version, never
/// from the remote file name.
fn managed_install(candidate: &Candidate) -> Result<ContentInstallFile, String> {
    let path = SafePath::new(&format!("mods/{}-{}.jar", candidate.product.mod_id(), candidate.version))
        .ok_or("The managed mod path is invalid")?;
    Ok(ContentInstallFile {
        replace_old: None,
        path: ContentInstallPath::Safe(path),
        download: ContentDownload::VerifiedFile {
            path: candidate.jar.path.clone(),
            sha256: candidate.jar.sha256,
        },
        content_source: ContentSource::Manual,
        reason: ContentInstallReason::Standalone,
    })
}

fn unavailable_message(product: Product, minecraft: &str, discovery: Discovery) -> String {
    let name = product.display_name();
    match discovery {
        Discovery::Incompatible { version, reason } => {
            format!("{name} {version} can't be used with Minecraft {minecraft}: {reason}")
        },
        Discovery::NoRelease | Discovery::Found(_) | Discovery::UpToDate => {
            format!("No published {name} release supports Minecraft {minecraft}")
        },
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use aurora::jar::Dependency;

    use super::*;

    fn switcher_versions(json: &str) -> Arc<ModrinthProjectVersionsResult> {
        Arc::new(serde_json::from_str(json).unwrap())
    }

    #[test]
    fn aurora_profile_skips_unavailable_switcher_and_keeps_fabric_api() {
        for versions in [
            Ok(switcher_versions("[]")),
            Ok(switcher_versions(
                r#"[
                    {"id":"old","project_id":"cudtvDnd","game_versions":["26.3"],"loaders":["fabric"],"files":[]},
                    {"id":"other","project_id":"cudtvDnd","game_versions":["26.4.1"],"loaders":["neoforge"],"files":[]}
                ]"#,
            )),
            Err(MetaLoadError::NonOK(404)),
        ] {
            let mut warning = String::new();
            let files = aurora_profile_modrinth_files("26.4.1".into(), versions, |message| warning = message);
            assert!(warning.contains("In-Game Account Switcher") && warning.contains("26.4.1"));
            assert_eq!(files.len(), 1);
            assert!(matches!(
                &files[0].download,
                ContentDownload::Modrinth { project_id, .. } if project_id.as_ref() == "P7dR8mSH"
            ));
        }
    }

    #[test]
    fn aurora_profile_includes_account_switcher_and_one_fabric_api() {
        let versions = switcher_versions(
            r#"[{"id":"match","project_id":"cudtvDnd","game_versions":["26.3"],"loaders":["fabric"],"files":[]}]"#,
        );
        let files = aurora_profile_modrinth_files("26.3".into(), Ok(versions), |message| panic!("{message}"));
        for (id, expected_version) in [("P7dR8mSH", None), ("cudtvDnd", Some("match"))] {
            let source = ContentSource::ModrinthProject { project_id: id.into() };
            let mut installs = files.iter().filter(|file| file.content_source == source);
            let file = installs.next().expect("missing Aurora profile mod");
            assert!(installs.next().is_none());
            assert!(matches!(
                &file.download,
                ContentDownload::Modrinth {
                    project_id,
                    version_id,
                    install_dependencies: false,
                } if project_id.as_ref() == id && version_id.as_deref() == expected_version
            ));
        }
    }

    fn jar_with_fabric_json(json: &str) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(json.as_bytes()).unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn temp_mods_dir(label: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("aurora-backend-mods-{label}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn set_mod_enabled_renames_safely_and_rejects_traversal_or_clashes() {
        let dir = temp_mods_dir("toggle");
        std::fs::write(dir.join("sodium-0.6.jar"), b"fake").unwrap();

        assert!(set_mod_enabled_in_dir(&dir, "../escape.jar", false).is_err());
        assert!(set_mod_enabled_in_dir(&dir, "sub/mod.jar", false).is_err());
        assert!(set_mod_enabled_in_dir(&dir, "sub\\mod.jar", false).is_err());

        assert_eq!(set_mod_enabled_in_dir(&dir, "sodium-0.6.jar", false).unwrap(), true);
        assert!(!dir.join("sodium-0.6.jar").exists());
        assert!(dir.join("sodium-0.6.jar.disabled").exists());

        // Re-enabling works and refuses to overwrite an existing sibling.
        std::fs::write(dir.join("sodium-0.6.jar"), b"other").unwrap();
        assert!(set_mod_enabled_in_dir(&dir, "sodium-0.6.jar.disabled", true).is_err());
        std::fs::remove_file(dir.join("sodium-0.6.jar")).unwrap();
        assert_eq!(set_mod_enabled_in_dir(&dir, "sodium-0.6.jar.disabled", true).unwrap(), true);
        assert!(dir.join("sodium-0.6.jar").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn set_content_enabled_refuses_overwrite_and_handles_uppercase_suffix() {
        let dir = temp_mods_dir("content-toggle");
        std::fs::write(dir.join("pack.zip"), b"enabled copy").unwrap();
        std::fs::write(dir.join("pack.zip.disabled"), b"disabled copy").unwrap();

        // Disabling must not replace the existing disabled copy, and vice versa.
        assert!(set_content_enabled_at(&dir.join("pack.zip"), false).is_err());
        assert!(set_content_enabled_at(&dir.join("pack.zip.disabled"), true).is_err());
        assert_eq!(std::fs::read(dir.join("pack.zip")).unwrap(), b"enabled copy");
        assert_eq!(std::fs::read(dir.join("pack.zip.disabled")).unwrap(), b"disabled copy");

        // Already in the requested state.
        assert_eq!(set_content_enabled_at(&dir.join("pack.zip"), true).unwrap(), false);
        assert_eq!(set_content_enabled_at(&dir.join("pack.zip.disabled"), false).unwrap(), false);

        // An uppercase suffix is recognised instead of producing `.DISABLED.disabled`.
        std::fs::write(dir.join("shaders.zip.DISABLED"), b"shader").unwrap();
        assert_eq!(set_content_enabled_at(&dir.join("shaders.zip.DISABLED"), false).unwrap(), false);
        assert_eq!(set_content_enabled_at(&dir.join("shaders.zip.DISABLED"), true).unwrap(), true);
        assert_eq!(std::fs::read(dir.join("shaders.zip")).unwrap(), b"shader");

        // Folder resource packs toggle too.
        std::fs::create_dir(dir.join("folder-pack")).unwrap();
        assert_eq!(set_content_enabled_at(&dir.join("folder-pack"), false).unwrap(), true);
        assert!(dir.join("folder-pack.disabled").is_dir());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn checked_install_preserves_an_occupied_target_and_rejects_changed_cache_bytes() {
        let dir = temp_mods_dir("verified-install");
        let source = dir.join("source");
        let target = dir.join("aurora.jar");
        fs::write(&source, b"verified").unwrap();
        fs::write(&target, b"user mod").unwrap();
        let digest = Sha256::digest(b"verified").into();
        let install = || install_checked_file(&source, &target, |path| check_jar_bytes(path, 8, digest));
        assert!(install().is_err());
        assert_eq!(fs::read(&target).unwrap(), b"user mod");
        fs::remove_file(&target).unwrap();
        install().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"verified");
        fs::remove_file(&target).unwrap();
        fs::write(&source, b"tampered").unwrap();
        assert!(install().is_err());
        assert!(!target.exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn post_install_auto_disables_ephemera_when_renderer_mod_is_installed() {
        let dir = temp_mods_dir("auto-disable");
        std::fs::write(
            dir.join("ephemera-1.6.0.jar"),
            jar_with_fabric_json(r#"{"id":"ephemera","version":"1.6.0","name":"Ephemera"}"#),
        )
        .unwrap();
        std::fs::write(
            dir.join("sodium-0.6.13.jar"),
            jar_with_fabric_json(r#"{"id":"sodium","version":"0.6.13","name":"Sodium"}"#),
        )
        .unwrap();

        let scanned = conflicts::scan_mods_dir(&dir);
        let actions = plan_post_install_conflicts(&scanned, &["sodium-0.6.13.jar".into()]);
        assert_eq!(actions.auto_disable_ephemera, vec![("ephemera-1.6.0.jar".into(), "Sodium".into())]);
        assert!(actions.warnings.is_empty());

        // When Ephemera itself is installed alongside Sodium, it warns instead of auto-disabling Ephemera.
        let actions = plan_post_install_conflicts(&scanned, &["ephemera-1.6.0.jar".into()]);
        assert!(actions.auto_disable_ephemera.is_empty());
        assert_eq!(actions.warnings.len(), 1);
        assert!(actions.warnings[0].contains("Sodium"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn post_enable_warns_only_for_conflicts_involving_newly_enabled_mods() {
        let mut aurora = InstalledModEntry {
            file_name: "aurora-3.10.0.jar".into(),
            enabled: true,
            info: aurora::jar::InstalledModInfo {
                id: "aurora".into(),
                version: "3.10.0".into(),
                name: Some("Aurora Client".into()),
                environment: Some("client".into()),
                provides: vec![],
                breaks: vec![Dependency {
                    mod_id: "betterhitreg".into(),
                    requirement: "*".into(),
                }],
                nested: vec![],
            },
        };
        let betterhitreg = InstalledModEntry {
            file_name: "betterhitreg.jar".into(),
            enabled: true,
            info: aurora::jar::InstalledModInfo {
                id: "betterhitreg".into(),
                version: "1.0.0".into(),
                name: Some("BetterHitReg".into()),
                environment: Some("client".into()),
                provides: vec![],
                breaks: vec![],
                nested: vec![],
            },
        };
        let minihud = InstalledModEntry {
            file_name: "minihud.jar".into(),
            enabled: true,
            info: aurora::jar::InstalledModInfo {
                id: "minihud".into(),
                version: "1.0.0".into(),
                name: Some("MiniHUD".into()),
                environment: Some("client".into()),
                provides: vec![],
                breaks: vec![],
                nested: vec![],
            },
        };
        let installed = vec![aurora.clone(), betterhitreg, minihud];

        // Enabling an unrelated mod doesn't emit a false warning.
        assert!(post_enable_conflict_warnings(&installed, &["minihud.jar".into()]).is_empty());

        // Enabling the broken mod or Aurora Client emits a warning.
        let warnings = post_enable_conflict_warnings(&installed, &["betterhitreg.jar".into()]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("BetterHitReg"));

        let warnings = post_enable_conflict_warnings(&installed, &["aurora-3.10.0.jar".into()]);
        assert_eq!(warnings.len(), 1);

        // If Aurora is disabled, no warning.
        aurora.enabled = false;
        let disabled_installed = vec![aurora, installed[1].clone()];
        assert!(post_enable_conflict_warnings(&disabled_installed, &["betterhitreg.jar".into()]).is_empty());
    }
}
