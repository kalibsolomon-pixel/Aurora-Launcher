use std::{path::Path, sync::Arc};

use bridge::{instance::InstanceID, message::WorldBackupSummary};

use crate::{BackendState, fs::FolderChanges};

fn to_bridge_summary(summary: aurora::world_backups::WorldBackupSummary) -> WorldBackupSummary {
    WorldBackupSummary {
        id: Arc::from(summary.id.as_str()),
        world_directory: Arc::from(summary.world_directory.as_str()),
        created_at_ms: summary.created_at_ms,
        size_bytes: summary.size_bytes,
        label: summary.label.as_deref().map(Arc::from),
    }
}

impl BackendState {
    fn world_backup_paths(
        &self,
        id: InstanceID,
        require_stopped: bool,
        busy_message: &str,
    ) -> Result<(Arc<Path>, Arc<Path>), Arc<str>> {
        let state = self.instance_state.read();
        let Some(instance) = state.instances.get(id) else {
            return Err(Arc::from("Instance not found."));
        };
        if require_stopped && instance.is_running_or_launching() {
            return Err(Arc::from(busy_message));
        }
        let saves = &instance.saves_path;
        if **saves != *instance.root_path.join(".minecraft").join("saves") {
            return Err(Arc::from("The saves folder is outside the instance's folder."));
        }
        // A sync group shares saves through a link to the synced store; back up and restore the store itself.
        let is_link = std::fs::symlink_metadata(saves).is_ok_and(|meta| crate::storage::is_reparse_or_symlink(&meta));
        let saves = if is_link {
            let store = crate::syncing::synced_store(saves, &self.directories.synced_dir)
                .ok_or_else(|| Arc::<str>::from("The saves folder links somewhere Aurora doesn't manage."))?;
            Arc::from(store.as_path())
        } else {
            saves.clone()
        };
        Ok((instance.root_path.clone(), saves))
    }

    pub fn list_world_backups(&self, id: InstanceID, world_dir: &str) -> Result<Vec<WorldBackupSummary>, Arc<str>> {
        let (root_path, _) = self.world_backup_paths(id, false, "")?;
        let backups = aurora::world_backups::list_backups(&root_path, world_dir)
            .map_err(|err| Arc::<str>::from(err.to_string()))?;
        Ok(backups.into_iter().map(to_bridge_summary).collect())
    }

    pub fn create_world_backup(
        &self,
        id: InstanceID,
        world_dir: &str,
        label: Option<&str>,
    ) -> Result<WorldBackupSummary, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, saves_path) =
            self.world_backup_paths(id, true, "Close Minecraft before creating a world backup.")?;
        let summary = aurora::world_backups::create_backup(&root_path, &saves_path, world_dir, label)
            .map_err(|err| Arc::<str>::from(err.to_string()))?;
        Ok(to_bridge_summary(summary))
    }

    pub fn restore_world_backup(
        self: &Arc<Self>,
        id: InstanceID,
        world_dir: &str,
        backup_id: &str,
    ) -> Result<Option<WorldBackupSummary>, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, saves_path) =
            self.world_backup_paths(id, true, "Close Minecraft before restoring a world backup.")?;
        let pre_restore = aurora::world_backups::restore_backup(&root_path, &saves_path, world_dir, backup_id)
            .map_err(|err| Arc::<str>::from(err.to_string()))?;
        if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
            instance.mark_world_dirty(self, FolderChanges::all_dirty(), true);
        }
        Ok(pre_restore.map(to_bridge_summary))
    }

    pub fn delete_world_backup(&self, id: InstanceID, world_dir: &str, backup_id: &str) -> Result<(), Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, _) = self.world_backup_paths(id, false, "")?;
        aurora::world_backups::delete_backup(&root_path, world_dir, backup_id)
            .map_err(|err| Arc::<str>::from(err.to_string()))
    }
}
