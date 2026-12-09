//! File syncing between instances, in groups. Each sync group shares some folders and files among its members:
//! a shared folder is linked (a junction on Windows, a symlink elsewhere) to the group's own copy in the synced
//! folder, and a shared file is copied from whichever member changed it last when an instance starts.
//!
//! No data is dropped along the way. When a folder starts being shared, what each member already had is merged
//! into the shared copy (a name clash keeps both, the member's with its instance's name added). When an instance
//! stops sharing a folder, by leaving its group or the group no longer sharing it, it keeps a copy of the shared
//! contents in place of the link. Running instances are left alone and catch up when they next start.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use bridge::{
    instance::InstanceID,
    message::{SyncGroupState, SyncInstanceState, SyncState, SyncTargetState},
    safe_path::SafePath,
};
use relative_path::PathExt;
use rustc_hash::FxHashMap;
use schema::{
    backend_config::{DEFAULT_SYNC_GROUP, SyncGroup},
    instance::InstanceConfiguration,
};

use crate::{BackendStateInstances, directories::LauncherDirectories};

/// Inside the synced folder, the stores of groups other than the default one, which lives at the root.
const GROUP_STORES: &str = ".groups";

/// Serializes filesystem mutations on synced folders and files so background sync tasks never race each other.
static SYNC_FS_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Runs background sync filesystem mutations strictly in FIFO order on a dedicated worker thread.
pub fn enqueue_sync_task(task: impl FnOnce() + Send + 'static) {
    static WORKER: std::sync::OnceLock<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>> = std::sync::OnceLock::new();
    let sender = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let _ = std::thread::Builder::new().name("aurora-sync-worker".into()).spawn(move || {
            for job in rx {
                job();
            }
        });
        tx
    });
    if let Err(err) = sender.send(Box::new(task)) {
        log::error!("Sync worker stopped unexpectedly; running sync task inline");
        (err.0)();
    }
}

/// Snapshot of everything needed to bring one instance in line with its sync group without holding `instance_state`.
pub struct InstanceSyncWork {
    dot_minecraft: Arc<Path>,
    label: Arc<str>,
    group: Option<SyncGroup>,
    store: Option<PathBuf>,
    member_dirs: Vec<Arc<Path>>,
}

/// The group an instance belongs to: its own choice, or the group new instances join. None while it opts out.
pub fn group_for<'a>(configuration: &InstanceConfiguration, groups: &'a [SyncGroup]) -> Option<&'a SyncGroup> {
    if configuration.disable_file_syncing {
        return None;
    }
    match &configuration.sync_group {
        Some(id) => groups.iter().find(|group| &*group.id == id.as_str()),
        None => groups.iter().find(|group| group.join_new),
    }
}

/// Where a group keeps its shared copy.
pub fn store_dir(group_id: &str, directories: &LauncherDirectories) -> PathBuf {
    if group_id == DEFAULT_SYNC_GROUP {
        directories.synced_dir.to_path_buf()
    } else {
        directories.synced_dir.join(GROUP_STORES).join(group_id)
    }
}

/// Whether `name` can be shared: a safe relative path that does not reach into the groups' own stores.
pub fn is_valid_target(name: &str) -> bool {
    SafePath::new(name).is_some() && name.split(['/', '\\']).next() != Some(GROUP_STORES)
}

/// An instance in a group.
pub struct Member {
    pub id: InstanceID,
    pub name: Arc<str>,
    pub dot_minecraft: Arc<Path>,
    pub running: bool,
}

/// Every instance in `group`, in name order.
pub fn members(group: &SyncGroup, groups: &[SyncGroup], instances: &mut BackendStateInstances) -> Vec<Member> {
    let mut members: Vec<Member> = instances
        .instances
        .iter_mut()
        .filter_map(|instance| {
            let in_group = group_for(instance.configuration.get(), groups).is_some_and(|found| found.id == group.id);
            in_group.then(|| Member {
                id: instance.id,
                name: instance.name.as_str().into(),
                dot_minecraft: instance.dot_minecraft_path.clone(),
                running: !instance.processes.is_empty() || !instance.closing_processes.is_empty(),
            })
        })
        .collect();
    members.sort_by_key(|member| member.name.to_lowercase());
    members
}

/// Captures the sync work for one instance under `instances` without performing disk I/O.
pub fn plan_apply_to_instance(
    groups: &[SyncGroup],
    directories: &LauncherDirectories,
    id: InstanceID,
    instances: &mut BackendStateInstances,
) -> Option<InstanceSyncWork> {
    let instance = instances.instances.get_mut(id)?;
    let group = group_for(instance.configuration.get(), groups).cloned();
    let dot_minecraft = instance.dot_minecraft_path.clone();
    let label: Arc<str> = instance.name.as_str().into();
    let store = group.as_ref().map(|group| store_dir(&group.id, directories));
    let member_dirs = match &group {
        Some(group) => members(group, groups, instances)
            .into_iter()
            .map(|member| member.dot_minecraft)
            .collect(),
        None => Vec::new(),
    };
    Some(InstanceSyncWork {
        dot_minecraft,
        label,
        group,
        store,
        member_dirs,
    })
}

/// Runs a planned instance sync on a blocking worker without holding backend locks.
pub fn run_apply_to_instance(work: InstanceSyncWork, directories: &LauncherDirectories) {
    let _guard = SYNC_FS_LOCK.lock();
    _ = std::fs::create_dir_all(&work.dot_minecraft);

    detach_unwanted(&work.dot_minecraft, work.group.as_ref(), work.store.as_deref(), directories);

    let (Some(group), Some(store)) = (work.group, work.store) else {
        return;
    };
    for folder in &group.folders {
        let Some(path) = SafePath::new(folder) else {
            log::warn!("Skipping folder sync target because it is not a safe path: {folder}");
            continue;
        };
        if let Err(error) = attach_folder(&path, &store, &work.dot_minecraft, &work.label) {
            log::warn!("Unable to share {folder} with {}: {error}", work.label);
        }
    }

    for file in &group.files {
        sync_file(file, &store, &work.dot_minecraft, &work.member_dirs);
    }
}

/// Copies a shared file into `dot_minecraft` from the member that changed it last. `options.txt` is merged
/// instead, so each instance keeps its own resource pack order.
fn sync_file(file: &str, store: &Path, dot_minecraft: &Path, member_dirs: &[Arc<Path>]) {
    if file == "options.txt" {
        let fallback = store.join("fallback_options.txt");
        let target = dot_minecraft.join("options.txt");
        let combined = create_combined_options_txt(&fallback, &target, member_dirs);
        let bytes = combined.as_bytes();
        if std::fs::read(&fallback).ok().as_deref() != Some(bytes) {
            _ = crate::fs::write_atomic(&fallback, bytes);
        }
        if std::fs::read(&target).ok().as_deref() != Some(bytes) {
            _ = crate::fs::write_atomic(&target, bytes);
        }
    } else if let Some(path) = SafePath::new(file) {
        if let Some(latest) = find_latest(&path, member_dirs) {
            let target = path.to_path(dot_minecraft);
            if latest != target {
                if let Some(parent) = target.parent() {
                    _ = std::fs::create_dir_all(parent);
                }
                _ = crate::fs::fastcopy(&latest, &target, true, false);
            }
        }
    } else {
        log::warn!("Skipping file sync target because it is not a safe path: {file}");
    }
}

/// Removes links into the synced folder that `group` does not want here, keeping a copy of their contents.
fn detach_unwanted(
    dot_minecraft: &Path,
    group: Option<&SyncGroup>,
    store: Option<&Path>,
    directories: &LauncherDirectories,
) {
    // A link can only sit where some store has a matching folder, so the rest of the tree is never walked.
    let mut stores = vec![directories.synced_dir.to_path_buf()];
    if let Ok(read_dir) = std::fs::read_dir(directories.synced_dir.join(GROUP_STORES)) {
        stores.extend(read_dir.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_dir()));
    }

    let mut walk = walkdir::WalkDir::new(dot_minecraft).into_iter();
    while let Some(Ok(entry)) = walk.next() {
        if entry.depth() == 0 {
            continue;
        }
        let Some(target) = linking::target(entry.path()) else {
            if entry.file_type().is_dir()
                && let Ok(relative) = entry.path().relative_to(dot_minecraft)
                && !stores.iter().any(|store| relative.to_path(store).is_dir())
            {
                walk.skip_current_dir();
            }
            continue;
        };
        if entry.file_type().is_dir() {
            walk.skip_current_dir();
        }
        if !target.starts_with(&directories.synced_dir) {
            continue;
        }
        let Ok(relative) = entry.path().relative_to(dot_minecraft) else {
            continue;
        };
        let wanted = match (group, store) {
            (Some(group), Some(store)) => {
                group.folders.contains(relative.as_str())
                    && SafePath::new(relative.as_str()).is_some_and(|path| path.to_path(store) == target)
            },
            _ => false,
        };
        if !wanted && let Err(error) = detach_folder(entry.path()) {
            log::warn!("Unable to stop sharing {}: {error}", entry.path().display());
        }
    }
}

/// Links one shared folder of a group into an instance. What the instance had there is merged into the shared copy
/// first; a link to anything else in the synced folder is replaced, keeping a copy of it.
pub fn attach_folder(folder: &SafePath, store: &Path, dot_minecraft: &Path, label: &str) -> std::io::Result<()> {
    let shared = folder.to_path(store);
    let path = folder.to_path(dot_minecraft);
    if linking::is_targeting(&shared, &path) {
        return Ok(());
    }
    std::fs::create_dir_all(&shared)?;
    if linking::target(&path).is_some() {
        detach_folder(&path)?;
    }
    if path.is_dir() {
        merge_into(&path, &shared, label)?;
        std::fs::remove_dir(&path)?;
    } else if path.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a file is in the way"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    linking::link_dir(&shared, &path)
}

/// Unlinks a shared folder from an instance, leaving a copy of the shared contents in its place.
pub fn detach_folder(path: &Path) -> std::io::Result<()> {
    let Some(target) = linking::target(path) else {
        return Ok(());
    };
    linking::remove_link(path)?;
    if target.is_dir() {
        std::fs::create_dir_all(path)?;
        crate::fs::copy_content_recursive(&target, path, false, &|_, _| {})?;
    }
    Ok(())
}

/// Moves everything in `source` into `shared`. A name already taken there keeps both: the incoming one gets
/// `label` (its instance's name) added.
fn merge_into(source: &Path, shared: &Path, label: &str) -> std::io::Result<()> {
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type()?.is_dir();
        let mut destination = shared.join(&name);
        if destination.exists() || linking::target(&destination).is_some() {
            let candidate = Path::new(&name);
            let renamed = if is_dir {
                format!("{name} ({label})")
            } else {
                let stem = candidate.file_stem().unwrap_or_default().to_string_lossy();
                let extension = candidate.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                format!("{stem} ({label}){extension}")
            };
            destination = shared.join(crate::fs::unique_name(shared, &renamed, is_dir).as_ref());
        }
        std::fs::rename(entry.path(), destination)?;
    }
    Ok(())
}

fn find_latest(filename: &SafePath, member_dirs: &[Arc<Path>]) -> Option<PathBuf> {
    let mut latest_time = SystemTime::UNIX_EPOCH;
    let mut latest_path = None;

    for dot_minecraft in member_dirs {
        let path = filename.to_path(dot_minecraft);

        if let Ok(metadata) = std::fs::metadata(&path) {
            let mut time = SystemTime::UNIX_EPOCH;

            if let Ok(created) = metadata.created() {
                time = time.max(created);
            }
            if let Ok(modified) = metadata.modified() {
                time = time.max(modified);
            }

            if latest_path.is_none() || time > latest_time {
                latest_time = time;
                latest_path = Some(path);
            }
        }
    }

    latest_path
}

fn create_combined_options_txt(fallback: &Path, current: &Path, member_dirs: &[Arc<Path>]) -> String {
    let mut values = read_options_txt(fallback);

    let mut paths = Vec::new();

    for dot_minecraft in member_dirs {
        let mut path = dot_minecraft.to_path_buf();
        path.push("options.txt");

        let mut time = SystemTime::UNIX_EPOCH;

        if let Ok(metadata) = std::fs::metadata(&path) {
            if let Ok(created) = metadata.created() {
                time = time.max(created);
            }
            if let Ok(modified) = metadata.modified() {
                time = time.max(modified);
            }
        }

        paths.push((time, path));
    }

    paths.sort_by_key(|(time, _)| *time);

    for (_, path) in paths {
        let mut new_values = read_options_txt(&path);

        if path != current {
            new_values.remove("resourcePacks");
            new_values.remove("incompatibleResourcePacks");
        }

        for (key, value) in new_values {
            values.insert(key, value);
        }
    }

    create_options_txt(values)
}

fn create_options_txt(values: FxHashMap<String, String>) -> String {
    let mut options = String::new();

    for (key, value) in values {
        options.push_str(&key);
        options.push(':');
        options.push_str(&value);
        options.push('\n');
    }

    options
}

fn read_options_txt(path: &Path) -> FxHashMap<String, String> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return FxHashMap::default();
    };

    let mut values = FxHashMap::default();
    for line in content.split('\n') {
        let line = line.trim_ascii();
        if let Some((key, value)) = line.split_once(':') {
            values.insert(key.to_string(), value.to_string());
        }
    }
    values
}

/// Every group with its members and what each shared file and folder looks like across them, and every instance
/// with its group.
pub fn get_sync_state(
    groups: &[SyncGroup],
    instances: &mut BackendStateInstances,
    directories: &LauncherDirectories,
) -> SyncState {
    let mut instance_states: Vec<SyncInstanceState> = instances
        .instances
        .iter_mut()
        .filter(|instance| instance.name.as_str() != schema::quickplay::INSTANCE_NAME)
        .map(|instance| SyncInstanceState {
            id: instance.id,
            name: instance.name.as_str().into(),
            group: group_for(instance.configuration.get(), groups).map(|group| group.id.clone()),
        })
        .collect();
    instance_states.sort_by_key(|instance| instance.name.to_lowercase());

    let group_states = groups
        .iter()
        .map(|group| {
            let members = members(group, groups, instances);
            let store = store_dir(&group.id, directories);
            let mut targets = BTreeMap::new();
            for file in &group.files {
                let blocked: Vec<Arc<str>> = members
                    .iter()
                    .filter(|member| {
                        SafePath::new(file).is_none_or(|path| path.to_path(&member.dot_minecraft).is_dir())
                    })
                    .map(|member| member.name.clone())
                    .collect();
                targets.insert(
                    file.clone(),
                    SyncTargetState {
                        enabled: true,
                        is_file: true,
                        sync_count: members.len() - blocked.len(),
                        cannot_sync_count: blocked.len(),
                        cannot_sync_instances: blocked,
                    },
                );
            }
            for folder in &group.folders {
                let Some(path) = SafePath::new(folder) else {
                    continue;
                };
                let shared = path.to_path(&store);
                let (linked, waiting): (Vec<&Member>, Vec<&Member>) = members
                    .iter()
                    .partition(|member| linking::is_targeting(&shared, &path.to_path(&member.dot_minecraft)));
                targets.insert(
                    folder.clone(),
                    SyncTargetState {
                        enabled: true,
                        is_file: false,
                        sync_count: linked.len(),
                        cannot_sync_count: waiting.len(),
                        cannot_sync_instances: waiting.iter().map(|member| member.name.clone()).collect(),
                    },
                );
            }
            SyncGroupState {
                id: group.id.clone(),
                name: group.name.clone(),
                join_new: group.join_new,
                members: members.iter().map(|member| member.name.clone()).collect(),
                targets,
                folder: store.into(),
            }
        })
        .collect();

    SyncState {
        sync_folder: directories.synced_dir.clone(),
        groups: group_states,
        instances: instance_states,
    }
}

/// Starts or stops sharing `target` across a pre-snapshotted `members` list without holding backend locks.
pub fn run_apply_target(
    group: &SyncGroup,
    members: &[Member],
    target: &str,
    is_file: bool,
    enabled: bool,
    directories: &LauncherDirectories,
) -> Vec<String> {
    let _guard = SYNC_FS_LOCK.lock();
    let store = store_dir(&group.id, directories);
    let Some(path) = SafePath::new(target) else {
        return vec![format!("{target} is not a safe path")];
    };
    let mut problems = Vec::new();
    if is_file {
        if enabled {
            let member_dirs: Vec<Arc<Path>> = members.iter().map(|member| member.dot_minecraft.clone()).collect();
            for member in members.iter().filter(|member| !member.running) {
                sync_file(target, &store, &member.dot_minecraft, &member_dirs);
            }
        }
        return problems;
    }
    for member in members {
        if member.running {
            continue;
        }
        let result = if enabled {
            attach_folder(&path, &store, &member.dot_minecraft, &member.name)
        } else {
            detach_folder(&path.to_path(&member.dot_minecraft))
        };
        if let Err(error) = result {
            problems.push(format!("{}: {error}", member.name));
        }
    }
    problems
}

#[cfg(unix)]
mod linking {
    use std::path::{Path, PathBuf};

    pub fn link_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(original, link)
    }

    /// Where `link` points, if it is a link.
    pub fn target(link: &Path) -> Option<PathBuf> {
        if !link.symlink_metadata().ok()?.file_type().is_symlink() {
            return None;
        }
        std::fs::read_link(link).ok()
    }

    pub fn remove_link(link: &Path) -> std::io::Result<()> {
        std::fs::remove_file(link)
    }

    pub fn is_targeting(original: &Path, link: &Path) -> bool {
        target(link).is_some_and(|target| target == original)
    }
}

/// The synced store `link` points to, when it is a sync link into `synced_dir`; `None` for anything else.
pub(crate) fn synced_store(link: &Path, synced_dir: &Path) -> Option<PathBuf> {
    let target = linking::target(link)?;
    let target = target.canonicalize().ok()?;
    target.starts_with(synced_dir.canonicalize().ok()?).then_some(target)
}

#[cfg(windows)]
mod linking {
    use std::path::{Path, PathBuf};

    pub fn link_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        junction::create(original, link)
    }

    /// Where `link` points, if it is a junction.
    pub fn target(link: &Path) -> Option<PathBuf> {
        junction::get_target(link).ok()
    }

    pub fn remove_link(link: &Path) -> std::io::Result<()> {
        junction::delete(link)?;
        // Deleting the junction's target leaves an empty directory behind.
        match std::fs::remove_dir(link) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    pub fn is_targeting(original: &Path, link: &Path) -> bool {
        target(link).is_some_and(|target| target == original)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aurora-sync-test-{}-{name}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn group(id: &str, join_new: bool) -> SyncGroup {
        SyncGroup {
            id: id.into(),
            name: id.into(),
            join_new,
            ..Default::default()
        }
    }

    #[test]
    fn instances_join_their_own_group_or_the_one_for_new_instances() {
        let groups = vec![group("default", true), group("pvp", false)];
        let mut configuration = InstanceConfiguration::new("1.21".into(), schema::loader::Loader::Fabric);
        assert_eq!(group_for(&configuration, &groups).unwrap().id.as_ref(), "default");
        configuration.sync_group = Some("pvp".into());
        assert_eq!(group_for(&configuration, &groups).unwrap().id.as_ref(), "pvp");
        configuration.sync_group = Some("gone".into());
        assert!(group_for(&configuration, &groups).is_none());
        configuration.disable_file_syncing = true;
        configuration.sync_group = Some("pvp".into());
        assert!(group_for(&configuration, &groups).is_none());
        assert!(
            group_for(
                &InstanceConfiguration::new("1.21".into(), schema::loader::Loader::Fabric),
                &[group("pvp", false)]
            )
            .is_none()
        );
    }

    #[test]
    fn sharing_merges_existing_contents_and_stopping_keeps_a_copy() {
        let root = scratch("merge");
        let store = root.join("store");
        let first = root.join("first");
        let second = root.join("second");
        for (instance, world) in [(&first, "Survival"), (&second, "Survival")] {
            std::fs::create_dir_all(instance.join("saves").join(world)).unwrap();
            std::fs::write(
                instance.join("saves").join(world).join("level.dat"),
                instance.to_string_lossy().as_bytes(),
            )
            .unwrap();
        }
        std::fs::create_dir_all(second.join("saves").join("Creative")).unwrap();

        let saves = SafePath::new("saves").unwrap();
        attach_folder(&saves, &store, &first, "First").unwrap();
        attach_folder(&saves, &store, &second, "Second").unwrap();

        let mut shared: Vec<String> = std::fs::read_dir(store.join("saves"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        shared.sort();
        assert_eq!(shared, ["Creative", "Survival", "Survival (Second)"]);
        assert!(linking::is_targeting(&store.join("saves"), &first.join("saves")));
        assert!(linking::is_targeting(&store.join("saves"), &second.join("saves")));
        // Attaching again changes nothing.
        attach_folder(&saves, &store, &first, "First").unwrap();

        detach_folder(&second.join("saves")).unwrap();
        assert!(linking::target(&second.join("saves")).is_none());
        assert!(second.join("saves").join("Survival (Second)").join("level.dat").is_file());
        assert!(store.join("saves").join("Creative").is_dir());

        detach_folder(&first.join("saves")).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_groups_own_stores_cannot_be_shared() {
        assert!(is_valid_target("saves"));
        assert!(is_valid_target("config/xaero"));
        assert!(!is_valid_target(".groups"));
        assert!(!is_valid_target(".groups/pvp"));
        assert!(!is_valid_target("../saves"));
    }
}
