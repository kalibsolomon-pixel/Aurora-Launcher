//! Storage usage inspection, safe reconstructable-cache pruning, and instance install recovery.
//!
//! User content (`saves/`, `mods/`, `config/`, `screenshots/`, `servers.dat`, `options.txt`,
//! accounts, credentials, and world backups) is NEVER deleted here.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::Read,
    path::Path,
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
use sha1::{Digest, Sha1};

use crate::{BackendState, mod_metadata::ContentUpdateAction};

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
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

fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if is_reparse_or_symlink(&meta) {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total = total.saturating_add(dir_size(&entry.path()));
    }
    total
}

fn clear_directory_contents(dir: &Path) -> (usize, u64) {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return (0, 0);
    };
    if !meta.is_dir() || is_reparse_or_symlink(&meta) {
        return (0, 0);
    }
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(entry_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&entry_meta) {
            continue;
        }
        if entry_meta.is_file() {
            let len = entry_meta.len();
            if fs::remove_file(&path).is_ok() {
                removed_files += 1;
                freed_bytes = freed_bytes.saturating_add(len);
            }
        } else if entry_meta.is_dir() {
            let (sub_files, sub_bytes) = clear_directory_contents(&path);
            removed_files += sub_files;
            freed_bytes = freed_bytes.saturating_add(sub_bytes);
            let _ = fs::remove_dir(&path);
        }
    }
    (removed_files, freed_bytes)
}

fn validate_single_segment(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains('\0')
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

fn is_stale_staging_name(name: &str) -> bool {
    name.starts_with(".restore-")
        || name.starts_with(".old-")
        || (name.starts_with(".tmp-") && name.ends_with(".zip"))
        || (name.starts_with('.') && name.contains(".tmp-"))
}

fn count_or_clean_instance_staging(instance_root: &Path, clean: bool) -> (usize, u64) {
    let mut count = 0usize;
    let mut freed = 0u64;
    for folder_name in [".world-backups", ".aurora-rollback"] {
        let dir = instance_root.join(folder_name);
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_stale_staging_name(name) {
                continue;
            }
            let Ok(entry_meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&entry_meta) {
                continue;
            }
            let size = dir_size(&path);
            if clean {
                let ok = if entry_meta.is_dir() {
                    fs::remove_dir_all(&path).is_ok()
                } else {
                    fs::remove_file(&path).is_ok()
                };
                if ok {
                    count += 1;
                    freed = freed.saturating_add(size);
                }
            } else {
                count += 1;
                freed = freed.saturating_add(size);
            }
        }
    }
    (count, freed)
}

fn sha1_hex_file(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hex::encode(hasher.finalize()))
}

fn clean_corrupt_assets_and_libraries(assets_objects_dir: &Path, libraries_dir: &Path) -> (usize, u64) {
    let mut removed = 0usize;
    let mut freed = 0u64;

    // 1. Assets objects: `<objects>/<2-hex>/<40-hex-sha1>`. Remove only files whose SHA-1 disagrees with their name.
    if let Ok(buckets) = fs::read_dir(assets_objects_dir) {
        for bucket in buckets.flatten() {
            let bucket_path = bucket.path();
            let Ok(bucket_meta) = fs::symlink_metadata(&bucket_path) else {
                continue;
            };
            if !bucket_meta.is_dir() || is_reparse_or_symlink(&bucket_meta) {
                continue;
            }
            let Ok(objects) = fs::read_dir(&bucket_path) else {
                continue;
            };
            for obj in objects.flatten() {
                let obj_path = obj.path();
                let Ok(obj_meta) = fs::symlink_metadata(&obj_path) else {
                    continue;
                };
                if !obj_meta.is_file() || is_reparse_or_symlink(&obj_meta) {
                    continue;
                }
                let Some(expected_sha1) = obj_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if expected_sha1.len() != 40 || !expected_sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                let bad = obj_meta.len() == 0
                    || sha1_hex_file(&obj_path).is_none_or(|actual| !actual.eq_ignore_ascii_case(expected_sha1));
                if bad {
                    let len = obj_meta.len();
                    if fs::remove_file(&obj_path).is_ok() {
                        removed += 1;
                        freed = freed.saturating_add(len);
                    }
                }
            }
        }
    }

    // 2. Libraries: remove only 0-byte files or corrupt `.jar` files (cannot be opened as a ZIP archive).
    fn walk_libraries(dir: &Path, removed: &mut usize, freed: &mut u64) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_dir() {
                walk_libraries(&path, removed, freed);
            } else if meta.is_file() {
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let is_jar = name.to_ascii_lowercase().ends_with(".jar");
                let corrupt = meta.len() == 0
                    || (is_jar && File::open(&path).ok().and_then(|f| zip::ZipArchive::new(f).ok()).is_none());
                if corrupt {
                    let len = meta.len();
                    if fs::remove_file(&path).is_ok() {
                        *removed += 1;
                        *freed = freed.saturating_add(len);
                    }
                }
            }
        }
    }
    walk_libraries(libraries_dir, &mut removed, &mut freed);

    (removed, freed)
}

impl BackendState {
    fn any_instance_running(&self) -> bool {
        self.instance_state
            .read()
            .instances
            .iter()
            .any(|inst| !inst.processes.is_empty() || !inst.closing_processes.is_empty())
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

        let mut instances = Vec::with_capacity(instance_snapshots.len());
        let mut instances_bytes = 0u64;
        for (name, root, dot_mc) in instance_snapshots {
            let total_bytes = dir_size(&root);
            let mods_bytes = dir_size(&dot_mc.join("mods"));
            let saves_bytes = dir_size(&dot_mc.join("saves"));
            let backups_bytes =
                dir_size(&root.join(".world-backups")).saturating_add(dir_size(&root.join(".aurora-rollback")));
            let logs_bytes = dir_size(&dot_mc.join("logs")).saturating_add(dir_size(&dot_mc.join("crash-reports")));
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
        if let Ok(entries) = fs::read_dir(&self.directories.runtime_base_dir) {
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

        let shared_game_bytes = dir_size(&self.directories.assets_root_dir)
            .saturating_add(dir_size(&self.directories.libraries_dir))
            .saturating_add(dir_size(&self.directories.content_library_dir))
            .saturating_add(dir_size(&self.directories.log_configs_dir));
        let metadata_cache_bytes =
            dir_size(&self.directories.metadata_dir).saturating_add(dir_size(&self.directories.content_meta_dir));
        let aurora_jar_cache_bytes = dir_size(&self.directories.root_launcher_dir.join("aurora").join("jars"));
        let temp_bytes = dir_size(&self.directories.temp_dir);
        let other_bytes =
            dir_size(&self.directories.synced_dir).saturating_add(dir_size(&self.directories.skin_library_dir));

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
        if self.any_instance_running() {
            return Err(Arc::from("Close all running Minecraft instances before cleaning storage."));
        }

        let mut report = StoragePruneReport::default();

        if options.prune_temp {
            let (files, bytes) = clear_directory_contents(&self.directories.temp_dir);
            report.removed_files += files;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
        }

        if options.prune_metadata_cache {
            let (files1, bytes1) = clear_directory_contents(&self.directories.metadata_dir);
            let (files2, bytes2) = clear_directory_contents(&self.directories.content_meta_dir);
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
            for inst in self.instance_state.read().instances.iter() {
                for sha in rollback::referenced_sha256s(&inst.root_path) {
                    keep.insert(sha);
                }
            }
            let cache = JarCache::new(self.directories.root_launcher_dir.join("aurora").join("jars"));
            let pruned = cache.prune(&keep, 0, Duration::ZERO);
            report.removed_files += pruned.removed_files;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(pruned.freed_bytes);
        }

        for runtime_name in &options.remove_runtimes {
            if !validate_single_segment(runtime_name) {
                return Err(Arc::from(format!("Invalid runtime folder name '{runtime_name}'.")));
            }
            let target = self.directories.runtime_base_dir.join(runtime_name.as_ref());
            let Ok(meta) = fs::symlink_metadata(&target) else {
                continue;
            };
            if !meta.is_dir() || is_reparse_or_symlink(&meta) {
                continue;
            }
            let size = dir_size(&target);
            if fs::remove_dir_all(&target).is_ok() {
                report.removed_runtimes += 1;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(size);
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

        let total_bytes = dir_size(&root_path);
        let corrupt_mod_jars = scan_corrupt_mod_jars(&dot_mc.join("mods"));
        let (stale_temp_entries, _) = count_or_clean_instance_staging(&root_path, false);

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
        if self.any_instance_running() {
            return Err(Arc::from("Close all running Minecraft instances before running install recovery."));
        }
        let root_path = {
            let state = self.instance_state.read();
            let Some(instance) = state.instances.get(id) else {
                return Err(Arc::from("Instance not found."));
            };
            instance.root_path.clone()
        };

        let mut report = RecoveryCleanupReport::default();

        let (staging_removed, staging_bytes) = count_or_clean_instance_staging(&root_path, true);
        let (natives_removed, natives_bytes) = clear_directory_contents(&self.directories.temp_natives_base_dir);
        report.removed_temp_entries = staging_removed + natives_removed;
        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(staging_bytes).saturating_add(natives_bytes);

        if reset_metadata {
            let (_, meta_bytes) = clear_directory_contents(&self.directories.metadata_dir);
            self.meta.clear();
            report.cleared_metadata_cache = true;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(meta_bytes);
        }

        if clean_corrupt_shared_files {
            let (corrupt_removed, corrupt_bytes) = clean_corrupt_assets_and_libraries(
                &self.directories.assets_objects_dir,
                &self.directories.libraries_dir,
            );
            report.removed_corrupt_cache_files = corrupt_removed;
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(corrupt_bytes);
        }

        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("aurora-storage-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_corrupt_jars_and_cleans_only_corrupt_assets_and_libraries() {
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
        let good_obj = objects.join("aa").join(&good_sha1);
        fs::write(&good_obj, good_bytes).unwrap();

        let bad_sha1 = "0123456789abcdef0123456789abcdef01234567";
        let bad_obj = objects.join("aa").join(bad_sha1);
        fs::write(&bad_obj, b"corrupted bytes").unwrap();

        // Valid library jar vs corrupt library jar
        let good_lib = libs.join("com").join("example").join("ok.jar");
        fs::copy(&valid_mod, &good_lib).unwrap();
        let bad_lib = libs.join("com").join("example").join("corrupt.jar");
        fs::write(&bad_lib, b"truncated").unwrap();

        let (removed, freed) = clean_corrupt_assets_and_libraries(&objects, &libs);
        assert_eq!(removed, 2);
        assert!(freed > 0);
        assert!(good_obj.exists());
        assert!(!bad_obj.exists());
        assert!(good_lib.exists());
        assert!(!bad_lib.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn counts_and_cleans_only_stale_staging_entries_leaving_real_backups_intact() {
        let root = temp_dir("staging");
        let bk = root.join(".world-backups");
        let world_bk = bk.join("MyWorld");
        fs::create_dir_all(&world_bk).unwrap();
        let real_zip = world_bk.join("1700000000000.zip");
        fs::write(&real_zip, b"real-backup").unwrap();

        let stale_dir = bk.join(".restore-1234");
        fs::create_dir_all(&stale_dir).unwrap();
        fs::write(stale_dir.join("level.dat"), b"temp").unwrap();
        let stale_tmp = bk.join(".tmp-999.zip");
        fs::write(&stale_tmp, b"partial").unwrap();

        let (found, _) = count_or_clean_instance_staging(&root, false);
        assert_eq!(found, 2);
        let (cleaned, freed) = count_or_clean_instance_staging(&root, true);
        assert_eq!(cleaned, 2);
        assert!(freed > 0);
        assert!(real_zip.exists());
        assert!(!stale_dir.exists());
        assert!(!stale_tmp.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
