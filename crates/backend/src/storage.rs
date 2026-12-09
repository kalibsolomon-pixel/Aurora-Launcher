//! Storage usage inspection, safe reconstructable-cache pruning, and instance install recovery.
//!
//! User content (`saves/`, `mods/`, `config/`, `screenshots/`, `servers.dat`, `options.txt`,
//! accounts, credentials, and world backups) is NEVER deleted here.

use std::{
    collections::HashSet,
    fs::{self, File},
    path::{Component, Path},
    sync::Arc,
    time::Duration,
};

use aurora::{download::JarCache, rollback};
use bridge::{
    instance::InstanceID,
    message::{
        InstanceRecoveryReport, InstanceStorageEntry, RecoveryCleanupReport, RuntimeStorageEntry, StorageOverview,
        StoragePruneOptions, StoragePruneReport,
    },
};

use crate::{BackendState, mod_metadata::ContentUpdateAction};

pub(crate) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

pub(crate) fn plain_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !is_reparse_or_symlink(&meta))
}

fn managed_directory(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut current = root.to_path_buf();
    plain_directory(root)
        && relative.components().all(|component| {
            let Component::Normal(segment) = component else {
                return false;
            };
            current.push(segment);
            plain_directory(&current)
        })
}

fn plain_entries(path: &Path) -> impl Iterator<Item = (walkdir::DirEntry, fs::Metadata)> {
    walkdir::WalkDir::new(path)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .filter_entry(|entry| entry.metadata().is_ok_and(|meta| !is_reparse_or_symlink(&meta)))
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            (!is_reparse_or_symlink(&meta)).then_some((entry, meta))
        })
}

/// Computes an instance's total size and all breakdown buckets in a single filesystem walk.
fn instance_storage_breakdown(launcher_root: &Path, root: &Path) -> (u64, u64, u64, u64, u64) {
    if !managed_directory(launcher_root, root) {
        return (0, 0, 0, 0, 0);
    }
    let mut total_bytes = 0u64;
    let mut mods_bytes = 0u64;
    let mut saves_bytes = 0u64;
    let mut backups_bytes = 0u64;
    let mut logs_bytes = 0u64;

    for (entry, meta) in plain_entries(root) {
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let mut comps = rel.components();
        match comps.next() {
            Some(Component::Normal(first)) if first == ".minecraft" => {
                if let Some(Component::Normal(second)) = comps.next() {
                    if second == "mods" {
                        mods_bytes = mods_bytes.saturating_add(len);
                    } else if second == "saves" {
                        saves_bytes = saves_bytes.saturating_add(len);
                    } else if second == "logs" || second == "crash-reports" {
                        logs_bytes = logs_bytes.saturating_add(len);
                    }
                }
            },
            Some(Component::Normal(first))
                if first == ".world-backups" || first == ".aurora-rollback" || first == ".restore-points" =>
            {
                backups_bytes = backups_bytes.saturating_add(len);
            },
            _ => {},
        }
    }

    (total_bytes, mods_bytes, saves_bytes, backups_bytes, logs_bytes)
}

fn dir_size(path: &Path) -> u64 {
    plain_entries(path)
        .filter(|(_, meta)| meta.is_file())
        .fold(0u64, |total, (_, meta)| total.saturating_add(meta.len()))
}

fn clear_directory_contents(root: &Path, dir: &Path) -> (usize, u64) {
    if !managed_directory(root, dir) {
        return (0, 0);
    }
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;
    let mut directories = Vec::new();
    for (entry, meta) in plain_entries(dir) {
        if entry.depth() == 0 {
            continue;
        }
        if meta.is_file() && fs::remove_file(entry.path()).is_ok() {
            removed_files += 1;
            freed_bytes = freed_bytes.saturating_add(meta.len());
        } else if meta.is_dir() {
            directories.push(entry.into_path());
        }
    }
    for directory in directories.into_iter().rev() {
        let _ = fs::remove_dir(directory);
    }
    (removed_files, freed_bytes)
}

fn validate_single_segment(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.ends_with(['.', ' '])
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn scan_corrupt_mod_jars(mods_dir: &Path) -> Vec<Arc<str>> {
    let mut corrupt = Vec::new();
    let Ok(entries) = fs::read_dir(mods_dir) else {
        return corrupt;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || is_reparse_or_symlink(&meta) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.to_ascii_lowercase().ends_with(".jar") {
            continue;
        }
        if meta.len() == 0 {
            corrupt.push(Arc::from(name));
            continue;
        }
        let valid_zip = File::open(&path).ok().and_then(|f| zip::ZipArchive::new(f).ok()).is_some();
        if !valid_zip {
            corrupt.push(Arc::from(name));
        }
    }
    corrupt.sort();
    corrupt
}

fn count_instance_staging(instance_root: &Path) -> usize {
    [".world-backups", ".aurora-rollback"]
        .into_iter()
        .map(|name| instance_root.join(name))
        .filter(|dir| managed_directory(instance_root, dir))
        .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
        .filter(|entry| {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            name.starts_with(".restore-")
                || name.starts_with(".old-")
                || (name.starts_with(".tmp-") && name.ends_with(".zip"))
                || (name.starts_with('.') && name.contains(".tmp-"))
        })
        .count()
}

fn clean_corrupt_assets(root: &Path, objects_dir: &Path) -> (usize, u64) {
    if !managed_directory(root, objects_dir) {
        return (0, 0);
    }
    let mut removed = 0usize;
    let mut freed = 0u64;
    let Ok(buckets) = fs::read_dir(objects_dir) else {
        return (removed, freed);
    };
    for bucket in buckets.flatten() {
        let bucket_name = bucket.file_name();
        let Some(prefix) = bucket_name.to_str().filter(|name| name.len() == 2) else {
            continue;
        };
        if !plain_directory(&bucket.path()) {
            continue;
        }
        let Ok(objects) = fs::read_dir(bucket.path()) else {
            continue;
        };
        for object in objects.flatten() {
            let name = object.file_name();
            let Some(expected) = name.to_str().filter(|name| name.len() == 40) else {
                continue;
            };
            let mut digest = [0; 20];
            if hex::decode_to_slice(expected, &mut digest).is_err() || !expected[..2].eq_ignore_ascii_case(prefix) {
                continue;
            }
            let path = object.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_file()
                && !is_reparse_or_symlink(&meta)
                && matches!(crate::fs::check_sha1_hash(&path, digest), Ok(false))
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
                freed = freed.saturating_add(meta.len());
            }
        }
    }
    (removed, freed)
}

impl BackendState {
    pub(crate) fn any_instance_running(&self) -> bool {
        self.instance_state.read().instances.iter().any(|inst| inst.is_running_or_launching())
    }

    /// Computes a read-only storage breakdown across instances, shared game files, caches, and runtimes.
    pub fn get_storage_overview(&self) -> StorageOverview {
        let instance_snapshots: Vec<(Arc<str>, Arc<Path>, Arc<Path>)> = self
            .instance_state
            .read()
            .instances
            .iter()
            .filter(|inst| inst.name.as_str() != schema::quickplay::INSTANCE_NAME)
            .map(|inst| (Arc::from(inst.name.as_str()), inst.root_path.clone(), inst.dot_minecraft_path.clone()))
            .collect();

        let launcher_root = &self.directories.root_launcher_dir;
        let size_of = |path: &Path| {
            if managed_directory(launcher_root, path) {
                dir_size(path)
            } else {
                0
            }
        };
        let mut instances = Vec::with_capacity(instance_snapshots.len());
        let mut instances_bytes = 0u64;
        for (name, root, _dot_mc) in instance_snapshots {
            let (total_bytes, mods_bytes, saves_bytes, backups_bytes, logs_bytes) =
                instance_storage_breakdown(launcher_root, &root);
            instances_bytes = instances_bytes.saturating_add(total_bytes);
            instances.push(InstanceStorageEntry {
                name,
                total_bytes,
                mods_bytes,
                saves_bytes,
                backups_bytes,
                logs_bytes,
            });
        }
        instances.sort_by(|a, b| b.total_bytes.cmp(&a.total_bytes));

        let mut runtimes = Vec::new();
        let mut runtimes_bytes = 0u64;
        if managed_directory(launcher_root, &self.directories.runtime_base_dir)
            && let Ok(entries) = fs::read_dir(&self.directories.runtime_base_dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if !meta.is_dir() || is_reparse_or_symlink(&meta) {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let size_bytes = dir_size(&path);
                runtimes_bytes = runtimes_bytes.saturating_add(size_bytes);
                runtimes.push(RuntimeStorageEntry {
                    name: Arc::from(name),
                    size_bytes,
                });
            }
        }
        runtimes.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));

        let shared_game_bytes = size_of(&self.directories.assets_root_dir)
            .saturating_add(size_of(&self.directories.libraries_dir))
            .saturating_add(size_of(&self.directories.content_library_dir))
            .saturating_add(size_of(&self.directories.log_configs_dir));
        let metadata_cache_bytes =
            size_of(&self.directories.metadata_dir).saturating_add(size_of(&self.directories.content_meta_dir));
        let aurora_jar_cache_bytes = size_of(&self.directories.root_launcher_dir.join("aurora").join("jars"));
        let temp_bytes = size_of(&self.directories.temp_dir);
        let other_bytes =
            size_of(&self.directories.synced_dir).saturating_add(size_of(&self.directories.skin_library_dir));

        let total_bytes = instances_bytes
            .saturating_add(shared_game_bytes)
            .saturating_add(runtimes_bytes)
            .saturating_add(metadata_cache_bytes)
            .saturating_add(aurora_jar_cache_bytes)
            .saturating_add(temp_bytes)
            .saturating_add(other_bytes);

        StorageOverview {
            total_bytes,
            instances_bytes,
            shared_game_bytes,
            runtimes_bytes,
            metadata_cache_bytes,
            aurora_jar_cache_bytes,
            temp_bytes,
            other_bytes,
            instances,
            runtimes,
        }
    }

    /// Safely prunes selected reconstructable caches and/or managed Java runtimes while all instances are stopped.
    pub fn prune_storage(&self, options: StoragePruneOptions) -> Result<StoragePruneReport, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        if self.any_instance_running() {
            return Err(Arc::from("Close all running Minecraft instances before cleaning storage."));
        }

        let launcher_root = &self.directories.root_launcher_dir;
        if options.remove_runtimes.iter().any(|name| !validate_single_segment(name)) {
            return Err(Arc::from("Invalid runtime folder name."));
        }
        let mut report = StoragePruneReport::default();

        if options.prune_temp {
            // The temp root also contains the live launch wrapper and self-update files.
            for dir in [
                &*self.directories.temp_natives_base_dir,
                &self.directories.temp_dir.join("forge_installer"),
            ] {
                let (files, bytes) = clear_directory_contents(launcher_root, dir);
                report.removed_files += files;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
            }
        }

        if options.prune_metadata_cache {
            let (files1, bytes1) =
                clear_directory_contents(&self.directories.root_launcher_dir, &self.directories.metadata_dir);
            let (files2, bytes2) =
                clear_directory_contents(&self.directories.root_launcher_dir, &self.directories.content_meta_dir);
            self.meta.clear();
            report.removed_files += files1 + files2;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes1).saturating_add(bytes2);
        }

        if options.prune_aurora_jar_cache {
            let mut keep = HashSet::new();
            for action in self.mod_metadata_manager.updates.read().values() {
                if let ContentUpdateAction::Aurora(update) = action {
                    keep.insert(update.asset.sha256);
                }
            }
            let roots: Vec<_> =
                self.instance_state.read().instances.iter().map(|inst| inst.root_path.clone()).collect();
            for root in roots {
                if let Err(err) = std::fs::symlink_metadata(&root) {
                    return Err(Arc::<str>::from(format!(
                        "Could not access instance folder {} before pruning the Aurora JAR cache: {err}",
                        root.display()
                    )));
                }
                let shas = rollback::try_referenced_sha256s(&root).map_err(|err| {
                    Arc::<str>::from(format!(
                        "Could not read rollback history before pruning the Aurora JAR cache: {err}"
                    ))
                })?;
                keep.extend(shas);
            }
            let cache_path = launcher_root.join("aurora").join("jars");
            if managed_directory(launcher_root, &cache_path) {
                let pruned = JarCache::new(cache_path).prune(&keep, 0, Duration::ZERO);
                report.removed_files += pruned.removed_files;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(pruned.freed_bytes);
            }
        }

        for runtime_name in &options.remove_runtimes {
            let target = self.directories.runtime_base_dir.join(runtime_name.as_ref());
            if !managed_directory(launcher_root, &target) {
                continue;
            }
            let (files, bytes) = clear_directory_contents(launcher_root, &target);
            report.removed_files += files;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
            if fs::remove_dir(&target).is_ok() {
                report.removed_runtimes += 1;
            }
        }

        Ok(report)
    }

    /// Read-only health inspection for one instance (corrupt mod JARs, stale temp files, custom Java, metadata).
    pub fn inspect_instance_recovery(&self, id: InstanceID) -> Result<InstanceRecoveryReport, Arc<str>> {
        let (instance_name, root_path, dot_mc, custom_java) = {
            let mut state = self.instance_state.write();
            let Some(instance) = state.instances.get_mut(id) else {
                return Err(Arc::from("Instance not found."));
            };
            let custom_java = instance
                .configuration
                .get()
                .jvm_binary
                .as_ref()
                .filter(|cfg| cfg.enabled)
                .and_then(|cfg| cfg.path.clone());
            (
                Arc::from(instance.name.as_str()),
                instance.root_path.clone(),
                instance.dot_minecraft_path.clone(),
                custom_java,
            )
        };

        let launcher_root = &self.directories.root_launcher_dir;
        let total_bytes = if managed_directory(launcher_root, &root_path) {
            dir_size(&root_path)
        } else {
            0
        };
        let mods_dir = dot_mc.join("mods");
        let corrupt_mod_jars = if managed_directory(&dot_mc, &mods_dir) {
            scan_corrupt_mod_jars(&mods_dir)
        } else {
            Vec::new()
        };
        let stale_temp_entries = count_instance_staging(&root_path);

        let mut warnings = Vec::new();
        if let Some(java_path) = custom_java {
            if !java_path.is_file() {
                warnings.push(Arc::from(format!("Custom Java executable is missing: {}", java_path.display())));
            }
        }
        if let Err(err) = aurora::bisect::load(&root_path) {
            warnings.push(Arc::from(format!("Mod Bisect state file is unreadable: {err}")));
        }
        if let Err(err) = rollback::load(&root_path) {
            warnings.push(Arc::from(format!("Aurora rollback manifest is unreadable: {err}")));
        }

        Ok(InstanceRecoveryReport {
            instance_name,
            total_bytes,
            corrupt_mod_jars,
            stale_temp_entries,
            warnings,
        })
    }

    /// Safely cleans stale staging files, reconstructable metadata, and demonstrably corrupt shared game files.
    /// Never modifies worlds, mods, configs, or screenshots.
    pub fn run_instance_recovery(
        &self,
        id: InstanceID,
        reset_metadata: bool,
        clean_corrupt_shared_files: bool,
    ) -> Result<RecoveryCleanupReport, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        if self.any_instance_running() {
            return Err(Arc::from("Close all running Minecraft instances before running install recovery."));
        }
        if self.instance_state.read().instances.get(id).is_none() {
            return Err(Arc::from("Instance not found."));
        }

        let mut report = RecoveryCleanupReport::default();

        let (natives_removed, natives_bytes) =
            clear_directory_contents(&self.directories.root_launcher_dir, &self.directories.temp_natives_base_dir);
        report.removed_temp_entries = natives_removed;
        report.reclaimed_bytes = natives_bytes;

        if reset_metadata {
            let (_, meta_bytes) =
                clear_directory_contents(&self.directories.root_launcher_dir, &self.directories.metadata_dir);
            self.meta.clear();
            report.cleared_metadata_cache = true;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(meta_bytes);
        }

        if clean_corrupt_shared_files {
            let (corrupt_removed, corrupt_bytes) =
                clean_corrupt_assets(&self.directories.root_launcher_dir, &self.directories.assets_objects_dir);
            report.removed_corrupt_cache_files = corrupt_removed;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(corrupt_bytes);
        }

        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};
    use std::io::Write;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("aurora-storage-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_corrupt_jars_and_cleans_only_hash_mismatched_assets() {
        let root = temp_dir("recovery");
        let mods = root.join("mods");
        let objects = root.join("assets").join("objects");
        let libs = root.join("libraries");
        fs::create_dir_all(&mods).unwrap();
        fs::create_dir_all(&objects.join("aa")).unwrap();
        fs::create_dir_all(&libs.join("com").join("example")).unwrap();

        // Valid ZIP mod vs truncated/corrupt mod JAR
        let valid_mod = mods.join("good.jar");
        {
            let f = File::create(&valid_mod).unwrap();
            let mut z = zip::ZipWriter::new(f);
            z.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b"{}").unwrap();
            z.finish().unwrap();
        }
        fs::write(mods.join("empty.jar"), b"").unwrap();
        fs::write(mods.join("broken.jar"), b"not a zip").unwrap();

        let corrupt_mods = scan_corrupt_mod_jars(&mods);
        assert_eq!(corrupt_mods, vec![Arc::from("broken.jar"), Arc::from("empty.jar")]);

        // Valid asset object vs corrupted asset object
        let good_bytes = b"hello asset";
        let good_sha1 = hex::encode(Sha1::digest(good_bytes));
        fs::create_dir_all(objects.join(&good_sha1[..2])).unwrap();
        let good_obj = objects.join(&good_sha1[..2]).join(&good_sha1);
        fs::write(&good_obj, good_bytes).unwrap();

        let bad_sha1 = "0123456789abcdef0123456789abcdef01234567";
        fs::create_dir_all(objects.join("01")).unwrap();
        let bad_obj = objects.join("01").join(bad_sha1);
        let unknown = objects.join("aa").join(bad_sha1);
        fs::write(&unknown, b"not a recognized cache key").unwrap();
        fs::write(&bad_obj, b"corrupted bytes").unwrap();

        // Valid library jar vs corrupt library jar
        let good_lib = libs.join("com").join("example").join("ok.jar");
        fs::copy(&valid_mod, &good_lib).unwrap();
        let bad_lib = libs.join("com").join("example").join("corrupt.jar");
        fs::write(&bad_lib, b"truncated").unwrap();

        let (removed, freed) = clean_corrupt_assets(&root, &objects);
        assert_eq!(removed, 1);
        assert!(freed > 0);
        assert!(good_obj.exists());
        assert!(!bad_obj.exists());
        assert!(good_lib.exists());
        assert!(bad_lib.exists());
        assert!(unknown.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn skips_junctions_when_counting_and_pruning() {
        let root = temp_dir("junction");
        let cache = root.join("cache");
        let target = root.join("world");
        let link = cache.join("linked-world");
        fs::create_dir(&cache).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(cache.join("cached"), b"cache").unwrap();
        fs::write(target.join("level.dat"), b"world").unwrap();
        junction::create(&target, &link).unwrap();

        assert_eq!(dir_size(&cache), 5);
        assert_eq!(dir_size(&root), 10);
        assert_eq!(clear_directory_contents(&root, &link), (0, 0));
        assert_eq!(clear_directory_contents(&root, &cache), (1, 5));
        assert_eq!(fs::read(target.join("level.dat")).unwrap(), b"world");

        junction::delete(link).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reports_but_preserves_world_recovery_artifacts() {
        let root = temp_dir("staging");
        let bk = root.join(".world-backups");
        let world_bk = bk.join("MyWorld");
        fs::create_dir_all(&world_bk).unwrap();
        let real_zip = world_bk.join("1700000000000.zip");
        fs::write(&real_zip, b"real-backup").unwrap();

        let stale_dir = bk.join(".old-1234");
        fs::create_dir_all(&stale_dir).unwrap();
        fs::write(stale_dir.join("level.dat"), b"temp").unwrap();
        let stale_tmp = bk.join(".tmp-999.zip");
        fs::write(&stale_tmp, b"partial").unwrap();

        assert_eq!(count_instance_staging(&root), 2);
        assert!(real_zip.exists());
        assert!(stale_dir.join("level.dat").exists());
        assert!(stale_tmp.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
