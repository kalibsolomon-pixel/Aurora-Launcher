//! Restore points of an instance's `mods/` and `config/` (`aurora::restore_points`), with the instance checks the
//! crate can't make: the game is stopped, its mods folder isn't swapped out for a launch, no benchmark owns it, and
//! the game directory is the instance's own `.minecraft`.

use std::{path::Path, sync::Arc};

use aurora::restore_points::{self, RestoreDiff, RestoreReason};
use bridge::{
    instance::{ContentFolder, InstanceID},
    message::{RestorePointDiff, RestorePointReason, RestorePointRestored, RestorePointSummary},
};

use crate::{BackendState, fs::FolderChanges, instance::Instance};

fn to_bridge_reason(reason: RestoreReason) -> RestorePointReason {
    match reason {
        RestoreReason::Manual => RestorePointReason::Manual,
        RestoreReason::BeforeAuroraUpdate => RestorePointReason::BeforeAuroraUpdate,
        RestoreReason::BeforeModBisect => RestorePointReason::BeforeModBisect,
        RestoreReason::BeforeRestore => RestorePointReason::BeforeRestore,
    }
}

fn to_bridge_diff(diff: RestoreDiff) -> RestorePointDiff {
    let convert = |paths: Vec<String>| paths.into_iter().map(|path| Arc::from(path.as_str())).collect();
    RestorePointDiff {
        added: convert(diff.added),
        removed: convert(diff.removed),
        changed: convert(diff.changed),
    }
}

pub(crate) fn to_bridge_summary(summary: restore_points::RestorePointSummary) -> RestorePointSummary {
    RestorePointSummary {
        id: Arc::from(summary.id.as_str()),
        created_at_ms: summary.created_at_ms,
        reason: to_bridge_reason(summary.reason),
        label: summary.label.as_deref().map(Arc::from),
        file_count: summary.file_count,
        total_bytes: summary.total_bytes,
        delta_from_previous: summary.delta_from_previous.map(to_bridge_diff),
        skipped_trees: summary.skipped_trees.iter().map(|tree| Arc::from(tree.as_str())).collect(),
    }
}

fn error(err: impl ToString) -> Arc<str> {
    Arc::from(err.to_string())
}

/// Why an instance's mods and config can't be changed right now, if they can't.
pub(crate) fn mutation_blocker(instance: &Instance, benchmarking: bool) -> Option<&'static str> {
    if instance.is_running_or_launching() {
        Some("Close Minecraft before changing restore points.")
    } else if instance.frozen_mods_folder {
        Some("The instance's mods folder is still being restored after the last launch. Try again in a moment.")
    } else if benchmarking {
        Some("A benchmark is running on this instance.")
    } else {
        None
    }
}

impl BackendState {
    /// The instance's root and its own `.minecraft`, after checking nothing else owns the instance when `mutating`.
    fn restore_point_paths(&self, id: InstanceID, mutating: bool) -> Result<(Arc<Path>, Arc<Path>), Arc<str>> {
        let benchmarking = self.benchmarking.lock().contains(&id);
        let state = self.instance_state.read();
        let instance = state.instances.get(id).ok_or_else(|| Arc::<str>::from("Instance not found."))?;
        if mutating && let Some(blocker) = mutation_blocker(instance, benchmarking) {
            return Err(Arc::from(blocker));
        }
        if *instance.dot_minecraft_path != *instance.root_path.join(".minecraft") {
            return Err(Arc::from("The game folder is outside the instance's folder."));
        }
        Ok((instance.root_path.clone(), instance.dot_minecraft_path.clone()))
    }

    fn instance_is_running(&self, id: InstanceID) -> bool {
        self.instance_state
            .read()
            .instances
            .get(id)
            .is_none_or(|instance| instance.is_running_or_launching() || instance.frozen_mods_folder)
    }

    /// Takes an automatic restore point before an operation changes the instance's mods. The caller holds the
    /// maintenance permit and has checked the instance is stopped.
    pub(crate) fn create_automatic_restore_point(&self, id: InstanceID, reason: RestoreReason) -> Result<(), String> {
        let (root_path, game_dir) = self.restore_point_paths(id, false).map_err(|err| err.to_string())?;
        restore_points::create(&root_path, &game_dir, reason, None)
            .map(|_| ())
            .map_err(|err| format!("Could not take a restore point first: {err}"))
    }

    pub fn list_restore_points(&self, id: InstanceID) -> Result<Vec<RestorePointSummary>, Arc<str>> {
        let (root_path, _) = self.restore_point_paths(id, false)?;
        let points = restore_points::list(&root_path).map_err(error)?;
        Ok(points.into_iter().map(to_bridge_summary).collect())
    }

    pub fn create_restore_point(&self, id: InstanceID, label: Option<&str>) -> Result<RestorePointSummary, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, game_dir) = self.restore_point_paths(id, true)?;
        restore_points::create(&root_path, &game_dir, RestoreReason::Manual, label)
            .map(to_bridge_summary)
            .map_err(error)
    }

    pub fn preview_restore_point(&self, id: InstanceID, point_id: &str) -> Result<RestorePointDiff, Arc<str>> {
        let (root_path, game_dir) = self.restore_point_paths(id, false)?;
        restore_points::diff_against_current(&root_path, &game_dir, point_id)
            .map(to_bridge_diff)
            .map_err(error)
    }

    pub fn restore_restore_point(
        self: &Arc<Self>,
        id: InstanceID,
        point_id: &str,
    ) -> Result<RestorePointRestored, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, game_dir) = self.restore_point_paths(id, true)?;
        let outcome =
            restore_points::restore(&root_path, &game_dir, point_id, || self.instance_is_running(id)).map_err(error)?;
        tokio::task::spawn(Instance::load_content(self.clone(), id, ContentFolder::Mods));
        if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
            instance.mark_content_dirty(self, ContentFolder::Mods, FolderChanges::all_dirty(), true);
        }
        Ok(RestorePointRestored {
            restored: to_bridge_summary(outcome.restored),
            safety_point: outcome.safety_point.map(to_bridge_summary),
            diff: to_bridge_diff(outcome.diff),
        })
    }

    pub fn delete_restore_point(&self, id: InstanceID, point_id: &str) -> Result<(), Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, _) = self.restore_point_paths(id, false)?;
        restore_points::delete(&root_path, point_id).map_err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_summaries_and_diffs_for_the_frontend() {
        let summary = restore_points::RestorePointSummary {
            id: "1700000000000".into(),
            created_at_ms: 1_700_000_000_000,
            reason: RestoreReason::BeforeModBisect,
            label: Some("Before bisect".into()),
            file_count: 3,
            total_bytes: 42,
            delta_from_previous: Some(RestoreDiff {
                added: vec!["mods/a.jar".into()],
                removed: vec![],
                changed: vec!["config/b.json".into()],
            }),
            skipped_trees: vec!["config".into()],
        };
        let converted = to_bridge_summary(summary);
        assert_eq!(converted.reason, RestorePointReason::BeforeModBisect);
        assert_eq!(&*converted.id, "1700000000000");
        let delta = converted.delta_from_previous.unwrap();
        assert_eq!(delta.added, vec![Arc::<str>::from("mods/a.jar")]);
        assert_eq!(delta.changed, vec![Arc::<str>::from("config/b.json")]);
        assert_eq!(converted.skipped_trees, vec![Arc::<str>::from("config")]);
    }
}
