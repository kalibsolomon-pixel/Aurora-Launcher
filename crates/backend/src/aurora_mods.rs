//! Aurora Launcher's managed mods: bundling the Aurora Client and Ephemera into Fabric instances.
//!
//! Releases are found and verified by the `aurora` crate. Only verified JARs reach Pandora's content installer, which
//! copies them into the content library and the instance like any other mod.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use aurora::{
    Product,
    compat::Environment,
    conflicts::{self, ConflictKind, InstalledModEntry, ModConflict},
    discover::{Candidate, Discovery},
    download::JarCache,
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
};
use ustr::Ustr;

use crate::{
    BackendState,
    instance::Instance,
    metadata::items::{
        FabricLoaderManifestMetadataItem, MinecraftVersionManifestMetadataItem, MinecraftVersionMetadataItem,
    },
    mod_metadata::{ContentUpdateAction, ContentUpdateKey},
};

/// Fabric API's Modrinth project.
const FABRIC_API_PROJECT: &str = "P7dR8mSH";
const CACHE_PRUNE_KEEP_UNREFERENCED: usize = 4;
const CACHE_PRUNE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

impl BackendState {
    fn aurora_jar_cache(&self) -> JarCache {
        JarCache::new(self.directories.root_launcher_dir.join("aurora").join("jars"))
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
        let tracker = modal_action.push_tracker(format!("Finding {}", product.display_name()).into());
        tracker.set_total(1);
        let result = aurora::discover::latest_compatible(
            &self.http_client_provider.client(),
            &self.http_client_provider.redirecting(),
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
        let java_major = self.java_major_for(minecraft).await?;
        // Fabric Loader and Fabric API are left unset: Pandora launches the latest stable loader and installs the
        // newest Fabric API for this Minecraft version, both of which satisfy the products' requirements.
        let environment = Environment {
            minecraft: &minecraft,
            java_major,
            fabric_loader: None,
            fabric_api: None,
        };

        let client = match self.find_aurora_release(Product::Client, &environment, None, modal_action).await? {
            Discovery::Found(candidate) => candidate,
            other => return Err(unavailable_message(Product::Client, &minecraft, other)),
        };

        let mut files = vec![
            ContentInstallFile {
                replace_old: None,
                path: ContentInstallPath::Automatic,
                download: ContentDownload::Modrinth {
                    project_id: FABRIC_API_PROJECT.into(),
                    version_id: None,
                    install_dependencies: false,
                },
                content_source: ContentSource::ModrinthProject {
                    project_id: FABRIC_API_PROJECT.into(),
                },
                reason: ContentInstallReason::Dependency,
            },
            managed_install(&client)?,
        ];

        let mut keep_hashes = vec![client.jar.sha256];
        if include_ephemera {
            match self.find_aurora_release(Product::Ephemera, &environment, None, modal_action).await {
                Ok(Discovery::Found(ephemera)) => {
                    keep_hashes.push(ephemera.jar.sha256);
                    files.push(managed_install(&ephemera)?);
                },
                // Ephemera is optional; failing to add it never blocks the instance.
                Ok(other) => self.send.send_warning(unavailable_message(Product::Ephemera, &minecraft, other)),
                Err(error) => self.send.send_warning(format!("Ephemera was not added: {error}")),
            }
        }

        let tracker = modal_action.push_tracker("Creating instance".into());
        tracker.set_total(1);
        let path = self
            .create_instance_sanitized(&name, &minecraft, Loader::Fabric, icon)
            .ok_or("The instance could not be created")?;
        let instance = self
            .load_instance_from_path(&path, true, false)
            .ok_or("The new instance could not be loaded")?;
        tracker.set_count(1);
        tracker.set_finished(ProgressTrackerFinishType::Normal);

        let content = ContentInstall {
            target: InstallTarget::Instance(instance),
            loader: Loader::Fabric,
            minecraft_version: minecraft,
            files: files.into(),
        };
        self.install_content(content, modal_action.clone()).await;
        self.prune_aurora_jar_cache(&keep_hashes);
        Ok(())
    }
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
        // Pandora displays mod versions with a "v" prefix; Fabric versions never start with one.
        let installed_version = installed_version.strip_prefix('v').unwrap_or(installed_version);
        let fabric_api = fabric_api.map(|version| version.strip_prefix('v').unwrap_or(version));
        let java_major = match self.java_major_for(minecraft).await {
            Ok(java_major) => java_major,
            Err(error) => {
                self.send.send_warning(format!("Could not check {name} for updates: {error}"));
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
            &self.http_client_provider.redirecting(),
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
                self.send
                    .send_info(format!("{name} {version} is available but can't be used here: {reason}"));
                ContentUpdateAction::AlreadyUpToDate
            },
            Ok(Discovery::NoRelease) => ContentUpdateAction::ErrorNotFound,
            Err(error) => {
                self.send.send_warning(format!("Could not check {name} for updates: {error}"));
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
        if !instance.processes.is_empty() || !instance.closing_processes.is_empty() {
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
        let Some((summary, _)) = instance.try_get_content(content) else {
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

        let jar = self
            .aurora_jar_cache()
            .acquire(&self.http_client_provider.redirecting(), &update.asset)
            .await
            .map_err(|error| error.to_string())?;
        let candidate_info = aurora::jar::inspect(&jar.path).map_err(|error| error.to_string())?;

        let installed = conflicts::scan_mods_dir(&mods_dir);
        let all_conflicts = match update.product {
            Product::Client => conflicts::find_client_conflicts(&installed, &candidate_info),
            Product::Ephemera => conflicts::find_ephemera_conflicts(&installed, Some(&candidate_info)),
        };
        let user_conflicts: Vec<AuroraModConflict> = all_conflicts
            .into_iter()
            .filter(|conflict| conflict.kind != ConflictKind::DuplicateMod)
            .map(to_bridge_conflict)
            .collect();

        let fabric_loader_upgrade = self
            .planned_fabric_loader_upgrade(pinned_loader, &update.fabric_loader_requirement)
            .await?
            .map(|(from, to)| (Arc::from(from.as_str()), Arc::from(to.as_str())));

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
            .try_apply_aurora_update_inner(instance_id, content_id, conflict_resolution, &modal_action)
            .await
        {
            Ok(()) => modal_action.set_finished(),
            Err(error) => modal_action.set_finished_with_error(error.into()),
        }
        self.send.send(MessageToFrontend::Refresh);
    }

    /// Applies a checked Aurora update to one installed JAR. Returns `false` when the content has no Aurora update, so
    /// the caller handles it as usual.
    pub(crate) async fn try_apply_aurora_update(
        self: &Arc<Self>,
        instance: InstanceID,
        content: InstanceContentID,
        modal_action: &ModalAction,
    ) -> bool {
        let is_aurora = {
            let mut instance_state = self.instance_state.write();
            instance_state.instances.get_mut(instance).is_some_and(|inst| {
                let (loader, minecraft) = {
                    let configuration = inst.configuration.get();
                    (configuration.loader, configuration.minecraft_version)
                };
                inst.try_get_content(content).is_some_and(|(summary, _)| {
                    let key = ContentUpdateKey {
                        hash: summary.content_summary.hash,
                        loader,
                        version: minecraft,
                    };
                    matches!(
                        self.mod_metadata_manager.updates.read().get(&key),
                        Some(ContentUpdateAction::Aurora(_))
                    )
                })
            })
        };
        if !is_aurora {
            return false;
        }
        if let Err(error) = self
            .try_apply_aurora_update_inner(instance, content, AuroraConflictResolution::KeepConflicts, modal_action)
            .await
        {
            modal_action.set_finished_with_error(error.into());
        }
        true
    }

    async fn try_apply_aurora_update_inner(
        self: &Arc<Self>,
        instance_id: InstanceID,
        content_id: InstanceContentID,
        conflict_resolution: AuroraConflictResolution,
        modal_action: &ModalAction,
    ) -> Result<(), String> {
        let (update, old, loader, minecraft, pinned_loader, root_path, mods_dir) =
            self.pending_aurora_update(instance_id, content_id)?;

        // 1. Re-verify the candidate JAR against GitHub's SHA-256 before touching any file in the instance.
        let jar = self
            .aurora_jar_cache()
            .acquire(&self.http_client_provider.redirecting(), &update.asset)
            .await
            .map_err(|error| error.to_string())?;
        let candidate_info = aurora::jar::inspect(&jar.path).map_err(|error| error.to_string())?;

        // Re-check that the instance was not launched while downloading/verifying.
        let _ = self.pending_aurora_update(instance_id, content_id)?;

        // 2. Plan Fabric Loader upgrade without mutating configuration yet.
        let planned_loader_upgrade = self
            .planned_fabric_loader_upgrade(pinned_loader, &update.fabric_loader_requirement)
            .await?;

        // 3. Optionally disable conflicting user mods before swapping.
        if conflict_resolution == AuroraConflictResolution::DisableConflicts {
            let installed = conflicts::scan_mods_dir(&mods_dir);
            let all_conflicts = match update.product {
                Product::Client => conflicts::find_client_conflicts(&installed, &candidate_info),
                Product::Ephemera => conflicts::find_ephemera_conflicts(&installed, Some(&candidate_info)),
            };
            for conflict in &all_conflicts {
                if conflict.kind != ConflictKind::DuplicateMod {
                    set_mod_enabled_in_dir(&mods_dir, &conflict.file_name, false)?;
                }
            }
        }

        // 4. Compute destination path and save a SHA-256-verified rollback backup of the current JAR.
        let mut target_path = old.path.with_file_name(format!("{}-{}.jar", update.product.mod_id(), update.version));
        if !old.enabled {
            target_path.add_extension("disabled");
        }
        let previous_file_name = old
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("The installed mod filename is invalid.")?
            .to_owned();
        let updated_file_name = target_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("The updated mod filename is invalid.")?
            .to_owned();
        let previous_version = old
            .content_summary
            .version_str
            .strip_prefix('v')
            .unwrap_or(&old.content_summary.version_str)
            .to_owned();

        rollback::save_backup(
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
                loader_was_changed: planned_loader_upgrade.is_some(),
            },
        )
        .map_err(|err| format!("Could not save rollback backup: {err}"))?;

        // 5. Install the verified JAR (replaces old only after copy succeeds).
        let file = ContentInstallFile {
            replace_old: Some(old.path.clone()),
            path: ContentInstallPath::Raw(target_path.clone().into()),
            download: ContentDownload::File { path: jar.path },
            content_source: ContentSource::Manual,
            reason: ContentInstallReason::Update,
        };
        let content = ContentInstall {
            target: InstallTarget::Instance(instance_id),
            loader,
            minecraft_version: minecraft,
            files: [file].into(),
        };
        self.install_content(content, modal_action.clone()).await;

        if !target_path.is_file() {
            if old.path.is_file() {
                let _ = rollback::discard(&root_path, update.product);
            }
            return Err(format!(
                "Updating {} to {} did not complete; your previous JAR was preserved.",
                update.product.display_name(),
                update.version
            ));
        }

        // 6. Raise pinned Fabric Loader only after the new JAR is safely in place.
        if let Some((from, to)) = planned_loader_upgrade {
            if let Some(instance) = self.instance_state.write().instances.get_mut(instance_id) {
                instance
                    .configuration
                    .modify(|configuration| configuration.preferred_loader_version = Some(to));
            }
            self.send.send_info(format!(
                "Fabric Loader changed from {from} to {to} for {} {}",
                update.product.display_name(),
                update.version,
            ));
        }

        self.send.send_success(format!(
            "Updated {} to {}. Previous {} kept for rollback.",
            update.product.display_name(),
            update.version,
            previous_version,
        ));
        self.prune_aurora_jar_cache(&[jar.sha256]);
        Ok(())
    }

    /// Restores the saved previous JAR for `product` on `instance_id` after verifying its SHA-256.
    pub fn rollback_aurora_product(
        self: &Arc<Self>,
        instance_id: InstanceID,
        product: AuroraProduct,
    ) -> Result<Arc<str>, Arc<str>> {
        let product = from_bridge_product(product);
        let (root_path, mods_dir) = {
            let state = self.instance_state.read();
            let Some(instance) = state.instances.get(instance_id) else {
                return Err(Arc::from("The instance no longer exists."));
            };
            if !instance.processes.is_empty() || !instance.closing_processes.is_empty() {
                return Err(Arc::from(format!(
                    "Close Minecraft before rolling back {}.",
                    product.display_name()
                )));
            }
            (instance.root_path.clone(), instance.dot_minecraft_path.join("mods"))
        };

        let applied = rollback::apply_rollback(&root_path, &mods_dir, product)
            .map_err(|err| Arc::<str>::from(err.to_string()))?;

        let mut loader_note = String::new();
        if let Some(prev_loader) = applied.restore_pinned_loader {
            if let Some(instance) = self.instance_state.write().instances.get_mut(instance_id) {
                instance
                    .configuration
                    .modify(|configuration| configuration.preferred_loader_version = prev_loader.as_deref().map(Ustr::from));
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

        tokio::task::spawn_blocking(move || {
            for root in &instance_roots {
                for sha in rollback::referenced_sha256s(root) {
                    keep.insert(sha);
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
            .find(|loader| loader.stable && fits(&loader.version))
            .ok_or_else(|| format!("No stable Fabric Loader satisfies {requirement}"))?
            .version;
        Ok(Some((pinned, loader)))
    }

    async fn raise_pinned_fabric_loader_for(
        &self,
        instance: InstanceID,
        product: Product,
        version: &str,
        requirement: &str,
    ) -> Result<(), String> {
        let pinned = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(instance) else {
                return Err("The instance no longer exists".into());
            };
            instance.configuration.get().preferred_loader_version
        };
        let Some((pinned, loader)) = self.planned_fabric_loader_upgrade(pinned, requirement).await? else {
            return Ok(());
        };
        if let Some(instance) = self.instance_state.write().instances.get_mut(instance) {
            instance
                .configuration
                .modify(|configuration| configuration.preferred_loader_version = Some(loader));
        }
        self.send.send_info(format!(
            "Fabric Loader changed from {pinned} to {loader} for {} {version}",
            product.display_name(),
        ));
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
        let installed = conflicts::scan_mods_dir(&mods_dir);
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
            &self.http_client_provider.redirecting(),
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
        let installed = conflicts::scan_mods_dir(&mods_dir);
        let installed_fabric_api = conflicts::installed_fabric_api_version(&installed);
        let java_major = self.java_major_for(minecraft).await?;
        let environment = Environment {
            minecraft: &minecraft,
            java_major,
            fabric_loader: None,
            fabric_api: installed_fabric_api,
        };

        // Acquire and SHA-256 verify the release JAR before touching any existing mod.
        let candidate = match self.find_aurora_release(product, &environment, None, modal_action).await? {
            Discovery::Found(candidate) => candidate,
            other => return Err(unavailable_message(product, &minecraft, other)),
        };

        // Re-check that the instance was not started while downloading, and re-scan mods/.
        let (_, _, mods_dir) = self.require_stopped_fabric_instance(instance_id, product)?;
        let installed = conflicts::scan_mods_dir(&mods_dir);
        let installed_fabric_api = conflicts::installed_fabric_api_version(&installed);
        let all_conflicts = match product {
            Product::Client => conflicts::find_client_conflicts(&installed, &candidate.info),
            Product::Ephemera => conflicts::find_ephemera_conflicts(&installed, Some(&candidate.info)),
        };

        let loader_requirement = candidate.info.requirement("fabricloader").unwrap_or("*");
        self.raise_pinned_fabric_loader_for(instance_id, product, &candidate.version, loader_requirement)
            .await?;

        let mut disabled_names = Vec::new();
        for conflict in &all_conflicts {
            let should_disable = match conflict.kind {
                ConflictKind::DuplicateMod => true,
                ConflictKind::RendererConflict | ConflictKind::DeclaredBreak => {
                    conflict_resolution == AuroraConflictResolution::DisableConflicts
                },
            };
            if should_disable && set_mod_enabled_in_dir(&mods_dir, &conflict.file_name, false)? {
                if conflict.kind != ConflictKind::DuplicateMod
                    && !disabled_names.iter().any(|name| name == &conflict.display_name)
                {
                    disabled_names.push(conflict.display_name.clone());
                }
            }
        }

        let mut files = Vec::new();
        if product == Product::Client && installed_fabric_api.is_none() {
            files.push(ContentInstallFile {
                replace_old: None,
                path: ContentInstallPath::Automatic,
                download: ContentDownload::Modrinth {
                    project_id: FABRIC_API_PROJECT.into(),
                    version_id: None,
                    install_dependencies: false,
                },
                content_source: ContentSource::ModrinthProject {
                    project_id: FABRIC_API_PROJECT.into(),
                },
                reason: ContentInstallReason::Dependency,
            });
        }
        files.push(managed_install(&candidate)?);

        let content = ContentInstall {
            target: InstallTarget::Instance(instance_id),
            loader: Loader::Fabric,
            minecraft_version: minecraft,
            files: files.into(),
        };
        self.install_content(content, modal_action.clone()).await;

        let summary = if disabled_names.is_empty() {
            format!("Added {} {}.", product.display_name(), candidate.version)
        } else {
            format!(
                "Added {} {}. Disabled conflicting mods: {}.",
                product.display_name(),
                candidate.version,
                disabled_names.join(", ")
            )
        };
        self.send.send_success(summary);
        self.prune_aurora_jar_cache(&[candidate.jar.sha256]);
        Ok(())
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
        if !instance.processes.is_empty() {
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
        let mods_dir = {
            let instance_state = self.instance_state.read();
            let Some(instance) = instance_state.instances.get(instance_id) else {
                return;
            };
            if !instance.processes.is_empty() {
                self.send.send_warning("Cannot modify mods folder while instance is running");
                return;
            }
            instance.dot_minecraft_path.join("mods")
        };

        let mut changed_names = Vec::new();
        for name in file_names {
            match set_mod_enabled_in_dir(&mods_dir, name, enabled) {
                Ok(true) => {
                    let after = if enabled {
                        strip_disabled_suffix(name).unwrap_or(name.as_ref()).to_owned()
                    } else {
                        format!("{name}.disabled")
                    };
                    changed_names.push(after);
                },
                Ok(false) => {},
                Err(error) => {
                    self.send.send_warning(error);
                },
            }
        }

        if enabled && !changed_names.is_empty() {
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

fn strip_disabled_suffix(file_name: &str) -> Option<&str> {
    const SUFFIX: &str = ".disabled";
    if file_name.len() > SUFFIX.len() && file_name[file_name.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX) {
        Some(&file_name[..file_name.len() - SUFFIX.len()])
    } else {
        None
    }
}

/// Safely renames one regular mod file inside `mods_dir` between `<name>` and `<name>.disabled`.
/// Refuses path traversal, symlinks, reparse points, and overwriting an existing target file.
pub(crate) fn set_mod_enabled_in_dir(mods_dir: &Path, file_name: &str, enabled: bool) -> Result<bool, String> {
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains("..")
        || file_name.contains(':')
    {
        return Err(format!("Refused to modify unsafe mod path '{file_name}'"));
    }
    let source = mods_dir.join(file_name);
    if source.parent() != Some(mods_dir) {
        return Err(format!("Refused to modify mod outside mods folder: '{file_name}'"));
    }
    let meta =
        std::fs::symlink_metadata(&source).map_err(|error| format!("Could not inspect '{file_name}': {error}"))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(format!("Refused to modify link '{file_name}'"));
        }
    }
    if !meta.is_file() || meta.file_type().is_symlink() {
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
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err(format!("Cannot rename '{file_name}' because '{target_name}' already exists"));
    }
    std::fs::rename(&source, &target).map_err(|error| format!("Could not rename '{file_name}': {error}"))?;
    Ok(true)
}

/// Installs a verified JAR as `mods/<mod id>-<version>.jar`; the name comes from the validated release version, never
/// from the remote file name.
fn managed_install(candidate: &Candidate) -> Result<ContentInstallFile, String> {
    let path = SafePath::new(&format!("mods/{}-{}.jar", candidate.product.mod_id(), candidate.version))
        .ok_or("The managed mod path is invalid")?;
    Ok(ContentInstallFile {
        replace_old: None,
        path: ContentInstallPath::Safe(path),
        download: ContentDownload::File {
            path: candidate.jar.path.clone(),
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
