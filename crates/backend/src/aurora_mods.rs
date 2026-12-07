//! Aurora Launcher's managed mods: bundling the Aurora Client and Ephemera into Fabric instances.
//!
//! Releases are found and verified by the `aurora` crate. Only verified JARs reach Pandora's content installer, which
//! copies them into the content library and the instance like any other mod.

use std::sync::Arc;

use aurora::{
    Product,
    compat::Environment,
    discover::{Candidate, Discovery},
    download::JarCache,
    github::ReleaseAsset,
};
use bridge::{
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget},
    instance::{InstanceContentID, InstanceContentSummary, InstanceID},
    message::{EmbeddedOrRaw, MessageToFrontend},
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
    metadata::items::{FabricLoaderManifestMetadataItem, MinecraftVersionManifestMetadataItem, MinecraftVersionMetadataItem},
    mod_metadata::{ContentUpdateAction, ContentUpdateKey},
};

/// Fabric API's Modrinth project.
const FABRIC_API_PROJECT: &str = "P7dR8mSH";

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
        if let Err(error) = self.try_create_aurora_instance(name, minecraft, include_ephemera, icon, &modal_action).await {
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
        let environment = Environment { minecraft: &minecraft, java_major, fabric_loader: None, fabric_api: None };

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
                content_source: ContentSource::ModrinthProject { project_id: FABRIC_API_PROJECT.into() },
                reason: ContentInstallReason::Dependency,
            },
            managed_install(&client)?,
        ];

        if include_ephemera {
            match self.find_aurora_release(Product::Ephemera, &environment, None, modal_action).await {
                Ok(Discovery::Found(ephemera)) => files.push(managed_install(&ephemera)?),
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
        let instance = self.load_instance_from_path(&path, true, false).ok_or("The new instance could not be loaded")?;
        tracker.set_count(1);
        tracker.set_finished(ProgressTrackerFinishType::Normal);

        let content = ContentInstall {
            target: InstallTarget::Instance(instance),
            loader: Loader::Fabric,
            minecraft_version: minecraft,
            files: files.into(),
        };
        self.install_content(content, modal_action.clone()).await;
        Ok(())
    }
}

/// A verified newer release for one installed Aurora Client or Ephemera JAR.
pub struct AuroraUpdate {
    pub product: Product,
    pub version: String,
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
        let environment = Environment { minecraft: &minecraft, java_major, fabric_loader: None, fabric_api };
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
                asset: candidate.asset,
            })),
            Ok(Discovery::UpToDate) => ContentUpdateAction::AlreadyUpToDate,
            Ok(Discovery::Incompatible { version, reason }) => {
                self.send.send_info(format!("{name} {version} is available but can't be used here: {reason}"));
                ContentUpdateAction::AlreadyUpToDate
            },
            Ok(Discovery::NoRelease) => ContentUpdateAction::ErrorNotFound,
            Err(error) => {
                self.send.send_warning(format!("Could not check {name} for updates: {error}"));
                ContentUpdateAction::ErrorNotFound
            },
        }
    }

    /// Applies a checked Aurora update to one installed JAR. Returns `false` when the content has no Aurora update, so
    /// the caller handles it as usual.
    pub(crate) async fn try_apply_aurora_update(
        self: &Arc<Self>,
        instance: InstanceID,
        content: InstanceContentID,
        modal_action: &ModalAction,
    ) -> bool {
        let pending = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(instance) else {
                return false;
            };
            let (loader, minecraft) = {
                let configuration = instance.configuration.get();
                (configuration.loader, configuration.minecraft_version)
            };
            let Some((summary, _)) = instance.try_get_content(content) else {
                return false;
            };
            let key = ContentUpdateKey { hash: summary.content_summary.hash, loader, version: minecraft };
            match self.mod_metadata_manager.updates.read().get(&key) {
                Some(ContentUpdateAction::Aurora(update)) => (update.clone(), summary.clone(), loader, minecraft),
                _ => return false,
            }
        };
        let (update, summary, loader, minecraft) = pending;

        match self.aurora_update_install(instance, &update, &summary).await {
            Ok(file) => {
                let content = ContentInstall {
                    target: InstallTarget::Instance(instance),
                    loader,
                    minecraft_version: minecraft,
                    files: [file].into(),
                };
                self.install_content(content, modal_action.clone()).await;
            },
            Err(error) => modal_action.set_finished_with_error(error.into()),
        }
        true
    }

    /// Re-verifies the update's JAR and raises a pinned Fabric Loader it needs. The old file is replaced only after the
    /// new one is in place, keeping its disabled state.
    async fn aurora_update_install(
        &self,
        instance: InstanceID,
        update: &AuroraUpdate,
        old: &InstanceContentSummary,
    ) -> Result<ContentInstallFile, String> {
        let jar = self
            .aurora_jar_cache()
            .acquire(&self.http_client_provider.redirecting(), &update.asset)
            .await
            .map_err(|error| error.to_string())?;
        self.raise_pinned_fabric_loader(instance, update).await?;

        let mut path = old.path.with_file_name(format!("{}-{}.jar", update.product.mod_id(), update.version));
        if !old.enabled {
            path.add_extension("disabled");
        }
        Ok(ContentInstallFile {
            replace_old: Some(old.path.clone()),
            path: ContentInstallPath::Raw(path.into()),
            download: ContentDownload::File { path: jar.path },
            content_source: ContentSource::Manual,
            reason: ContentInstallReason::Update,
        })
    }

    /// An unpinned instance already launches the latest stable loader. A pinned one that is too old moves to the newest
    /// stable loader the update accepts.
    async fn raise_pinned_fabric_loader(&self, instance: InstanceID, update: &AuroraUpdate) -> Result<(), String> {
        let pinned = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(instance) else {
                return Err("The instance no longer exists".into());
            };
            instance.configuration.get().preferred_loader_version
        };
        let requirement = update.fabric_loader_requirement.as_str();
        let fits = |version: &str| aurora::versions::satisfies(version, requirement).unwrap_or(false);
        let Some(pinned) = pinned.filter(|pinned| !fits(pinned)) else {
            return Ok(());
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
        if let Some(instance) = self.instance_state.write().instances.get_mut(instance) {
            instance.configuration.modify(|configuration| configuration.preferred_loader_version = Some(loader));
        }
        self.send.send_info(format!(
            "Fabric Loader changed from {pinned} to {loader} for {} {}",
            update.product.display_name(),
            update.version
        ));
        Ok(())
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
        download: ContentDownload::File { path: candidate.jar.path.clone() },
        content_source: ContentSource::Manual,
        reason: ContentInstallReason::Standalone,
    })
}

fn unavailable_message(product: Product, minecraft: &str, discovery: Discovery) -> String {
    let name = product.display_name();
    match discovery {
        Discovery::Incompatible { version, reason } => format!("{name} {version} can't be used with Minecraft {minecraft}: {reason}"),
        Discovery::NoRelease | Discovery::Found(_) | Discovery::UpToDate => {
            format!("No published {name} release supports Minecraft {minecraft}")
        },
    }
}
