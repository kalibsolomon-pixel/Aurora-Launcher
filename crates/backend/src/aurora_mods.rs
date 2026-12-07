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
};
use bridge::{
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget},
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
    metadata::items::{MinecraftVersionManifestMetadataItem, MinecraftVersionMetadataItem},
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
