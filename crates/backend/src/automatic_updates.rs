//! Startup maintenance uses the same verified downloads and transactions as manual updates.
use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
};

use aurora::Product;
use bridge::{
    instance::{ContentFolder, InstanceID},
    modal_action::ModalAction,
};
use schema::loader::Loader;

use crate::{
    BackendState,
    aurora_mods::{UpdatePolicy, managed_filename},
    instance::Instance,
    mod_metadata::{ContentUpdateAction, ContentUpdateKey},
    storage::plain_directory,
};

/// Avoid loading metadata, artwork and file watchers for unrelated modpacks.
fn has_managed_files(root: &Path) -> bool {
    let game = root.join(".minecraft");
    let mods = game.join("mods");
    if !plain_directory(root) || !plain_directory(&game) || !plain_directory(&mods) {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(mods) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { return false };
        let name = name.strip_suffix(".disabled").unwrap_or(name);
        let Some(stem) = name.strip_suffix(".jar") else {
            return false;
        };
        let Some((id, version)) = stem.split_once('-') else {
            return false;
        };
        Product::from_mod_id(id).is_some() && aurora::github::is_canonical_release_version(version)
    })
}

impl BackendState {
    pub(crate) fn automatic_updates_active(&self) -> bool {
        !bridge::quit::restart_requested()
            && !self.manual_updates.load(Ordering::Acquire)
            && !self.should_quit.load(Ordering::Acquire)
            && !self.gameplay.network_deferred()
    }

    pub(crate) async fn wait_for_update_idle(&self) -> bool {
        while !self.manual_updates.load(Ordering::Acquire)
            && !self.should_quit.load(Ordering::Acquire)
            && !bridge::quit::restart_requested()
        {
            if !self.has_active_work() && !self.gameplay.network_deferred() && self.benchmarking.lock().is_empty() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        false
    }

    pub(crate) async fn update_instances_at_startup(self: &Arc<Self>) {
        let instances: Vec<_> = self
            .instance_state
            .read()
            .instances
            .iter()
            .map(|instance| (instance.id, instance.root_path.clone()))
            .collect();
        for (id, root) in instances {
            if !self.wait_for_update_idle().await {
                break;
            }
            if !self.gameplay.run_file_work(move |_| has_managed_files(&root)).await.unwrap_or(false) {
                continue;
            }
            // Reload between products. A Client update can change both content IDs and the loader pin.
            for product in Product::ALL {
                if !self.wait_for_update_idle().await {
                    return;
                }
                if let Err(error) = self.update_product_at_startup(id, product).await {
                    log::warn!("Skipped automatic {} update for {id:?}: {error}", product.display_name());
                }
            }
        }
    }

    async fn update_product_at_startup(self: &Arc<Self>, id: InstanceID, product: Product) -> Result<(), String> {
        let (minecraft, name, root) = {
            let mut state = self.instance_state.write();
            let instance = state.instances.get_mut(id).ok_or("Instance removed")?;
            if instance.is_running_or_launching() || instance.frozen_mods_folder {
                return Ok(());
            }
            let config = instance.configuration.get();
            if config.loader != Loader::Fabric {
                return Ok(());
            }
            (config.minecraft_version, instance.name, instance.root_path.clone())
        };
        let content = Instance::load_content(self.clone(), id, ContentFolder::Mods)
            .await
            .ok_or("Mods unavailable")?;
        let mut copies = content
            .iter()
            .filter(|entry| entry.content_summary.id.as_deref() == Some(product.mod_id()));
        let Some(old) = copies.next() else { return Ok(()) };
        let installed_version = &old.content_summary.version_str;
        let version = installed_version.strip_prefix('v').unwrap_or(installed_version);
        if copies.next().is_some()
            || !aurora::github::is_canonical_release_version(version)
            || old.path.file_name() != Some(managed_filename(product, version, old.enabled)?.as_ref())
        {
            return Ok(());
        }
        let fabric_api = content
            .iter()
            .find(|entry| entry.enabled && entry.content_summary.id.as_deref() == Some("fabric-api"))
            .map(|entry| entry.content_summary.version_str.as_ref());
        let action = self.check_aurora_update(product, version, minecraft, fabric_api).await;
        let ContentUpdateAction::Aurora(update) = &action else {
            return Ok(());
        };
        if aurora::rollback::skipped_version(&root, product)
            .map_err(|error| error.to_string())?
            .as_ref()
            == Some(&update.version)
        {
            return Ok(());
        }
        let new_version = update.version.clone();
        let installed =
            aurora::github::installed_asset(&self.http_client_provider.client(), product, version, &minecraft)
                .await
                .map_err(|err| err.to_string())?
                .ok_or("Unconfirmed installed release")?;
        let policy = UpdatePolicy::Automatic {
            installed,
            target: update.asset.sha256,
        };
        let key = ContentUpdateKey {
            hash: old.content_summary.hash,
            loader: Loader::Fabric,
            version: minecraft,
        };
        self.mod_metadata_manager.updates.write().insert(key, action);
        if self.wait_for_update_idle().await {
            let content_id = self.pending_aurora_content(id, product).await.ok_or("Instance changed")?;
            if let Err(error) =
                self.try_apply_aurora_update_inner(id, content_id, policy, &ModalAction::default()).await
            {
                if self.automatic_updates_active() {
                    self.send.send_warning(format!("Skipped {} in {name}. {error}", product.display_name()));
                }
                return Err(error);
            }
            self.send.send_updated(format!(
                "Updated {} to {new_version} in {name}. See What’s new.",
                product.display_name()
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_considers_managed_names_in_private_mods_folders() {
        let root = std::env::temp_dir().join(format!("aurora-auto-{}", uuid::Uuid::new_v4()));
        let mods = root.join(".minecraft/mods");
        std::fs::create_dir_all(&mods).unwrap();
        for name in ["custom.jar", "aurora-dev.jar", "ephemera-1.0.0-mc26.2.jar"] {
            std::fs::write(mods.join(name), []).unwrap();
        }
        assert!(!has_managed_files(&root));
        for name in ["aurora-3.4.1.jar", "ephemera-1.1.1.jar.disabled"] {
            let path = mods.join(name);
            std::fs::write(&path, []).unwrap();
            assert!(has_managed_files(&root));
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
