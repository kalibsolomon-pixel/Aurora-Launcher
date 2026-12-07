//! Explicit, lock-safe local ZIP backups and atomic restores for singleplayer worlds.
//!
//! Backups live under `<instance_root>/.world-backups/<world_dir>/<backup_id>.zip`.
//! Worlds are never mutated while Minecraft is running; restores automatically snapshot the current world first,
//! stage extraction in a private directory under `.world-backups/`, move the existing world aside as a safety copy,
//! promote the restored tree, and remove the old copy only after promotion succeeds.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_WORLD_FILES: usize = 50_000;
const MAX_WORLD_BYTES: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB per world backup
const MAX_BACKUPS_LISTED: usize = 100;
const BACKUPS_DIR_NAME: &str = ".world-backups";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldBackupSummary {
    pub id: String,
    pub world_directory: String,
    pub created_at_ms: u64,
    pub size_bytes: u64,
    pub label: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WorldBackupError(pub String);

fn failed(error: impl std::fmt::Display) -> WorldBackupError {
    WorldBackupError(format!("World backup failed: {error}"))
}

fn next_nonce() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{}-{}-{now}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

fn check_no_reparse(path: &Path) -> Result<fs::Metadata, WorldBackupError> {
    let meta = fs::symlink_metadata(path).map_err(failed)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(WorldBackupError(
                "Remove links or junctions inside the world folder before backing up or restoring.".into(),
            ));
        }
    }
    if meta.file_type().is_symlink() {
        return Err(WorldBackupError("Symlinked world files cannot be backed up or restored.".into()));
    }
    Ok(meta)
}

fn validate_world_dir(world_dir: &str) -> Result<(), WorldBackupError> {
    if world_dir.is_empty()
        || world_dir.len() > 128
        || world_dir == "."
        || world_dir == ".."
        || world_dir.starts_with('.')
        || world_dir.contains('/')
        || world_dir.contains('\\')
        || world_dir.contains(':')
        || world_dir.contains('\0')
    {
        return Err(WorldBackupError(format!("Invalid world folder name '{world_dir}'.")));
    }
    Ok(())
}

fn valid_backup_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 96 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn sanitize_label(label: Option<&str>) -> Option<String> {
    let raw = label?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' '))
        .take(32)
        .collect::<String>()
        .trim()
        .replace(' ', "_");
    (!cleaned.is_empty()).then_some(cleaned)
}

fn backups_container(instance_root: &Path) -> PathBuf {
    instance_root.join(BACKUPS_DIR_NAME)
}

fn backups_root(instance_root: &Path, world_dir: &str) -> PathBuf {
    backups_container(instance_root).join(world_dir)
}

/// Lists all valid local ZIP backups for `world_dir`, newest first.
pub fn list_backups(instance_root: &Path, world_dir: &str) -> Result<Vec<WorldBackupSummary>, WorldBackupError> {
    validate_world_dir(world_dir)?;
    let dir = backups_root(instance_root, world_dir);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    check_no_reparse(&dir)?;
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir).map_err(failed)?.flatten() {
        if out.len() >= MAX_BACKUPS_LISTED {
            break;
        }
        let path = entry.path();
        let Ok(meta) = check_no_reparse(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".zip") else {
            continue;
        };
        if !valid_backup_id(stem) {
            continue;
        }
        let (ts, label) = parse_backup_stem(stem);
        let created_at_ms = if ts > 0 {
            ts
        } else {
            meta.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        };
        out.push(WorldBackupSummary {
            id: stem.to_owned(),
            world_directory: world_dir.to_owned(),
            created_at_ms,
            size_bytes: meta.len(),
            label,
        });
    }
    out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms).then_with(|| b.id.cmp(&a.id)));
    Ok(out)
}

fn parse_backup_stem(stem: &str) -> (u64, Option<String>) {
    // Format is `<ms>[_<label>]` or `<ms>-<n>[_<label>]`.
    let (prefix, label) = match stem.split_once('_') {
        Some((prefix, lbl)) => (prefix, Some(lbl.replace('_', " "))),
        None => (stem, None),
    };
    let ts_str = prefix.split('-').next().unwrap_or(prefix);
    (ts_str.parse::<u64>().unwrap_or(0), label)
}

fn add_dir_to_zip(
    zip: &mut zip::ZipWriter<File>,
    root: &Path,
    current: &Path,
    files: &mut usize,
    bytes: &mut u64,
) -> Result<(), WorldBackupError> {
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for entry in fs::read_dir(current).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let path = entry.path();
        let meta = check_no_reparse(&path)?;
        let rel = path.strip_prefix(root).map_err(failed)?.to_string_lossy().replace('\\', "/");
        if meta.is_dir() {
            add_dir_to_zip(zip, root, &path, files, bytes)?;
        } else if meta.is_file() {
            if rel.ends_with("session.lock") {
                continue;
            }
            *files += 1;
            *bytes = bytes.saturating_add(meta.len());
            if *files > MAX_WORLD_FILES || *bytes > MAX_WORLD_BYTES {
                return Err(WorldBackupError("This world exceeds the 50,000-file / 4 GiB backup limit.".into()));
            }
            zip.start_file(rel, opts).map_err(failed)?;
            let mut src = File::open(&path).map_err(failed)?;
            io::copy(&mut src, zip).map_err(failed)?;
        }
    }
    Ok(())
}

/// Creates a compressed ZIP backup of `<saves_dir>/<world_dir>` inside `<instance_root>/.world-backups/<world_dir>/`.
pub fn create_backup(
    instance_root: &Path,
    saves_dir: &Path,
    world_dir: &str,
    label: Option<&str>,
) -> Result<WorldBackupSummary, WorldBackupError> {
    validate_world_dir(world_dir)?;
    let world_path = saves_dir.join(world_dir);
    let world_meta = check_no_reparse(&world_path)
        .map_err(|_| WorldBackupError("That singleplayer world no longer exists or contains unsafe links.".into()))?;
    if !world_meta.is_dir() {
        return Err(WorldBackupError("That singleplayer world folder was not found.".into()));
    }

    let out_dir = backups_root(instance_root, world_dir);
    fs::create_dir_all(&out_dir).map_err(failed)?;
    check_no_reparse(&out_dir)?;

    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let clean_label = sanitize_label(label);
    let mut backup_id = match &clean_label {
        Some(lbl) => format!("{now_ms}_{lbl}"),
        None => format!("{now_ms}"),
    };
    let mut suffix = 1u32;
    while out_dir.join(format!("{backup_id}.zip")).exists() {
        backup_id = match &clean_label {
            Some(lbl) => format!("{now_ms}-{suffix}_{lbl}"),
            None => format!("{now_ms}-{suffix}"),
        };
        suffix += 1;
    }

    let final_path = out_dir.join(format!("{backup_id}.zip"));
    let tmp_path = out_dir.join(format!(".tmp-{}.zip", next_nonce()));

    let write_res = (|| -> Result<(), WorldBackupError> {
        let file = File::create(&tmp_path).map_err(failed)?;
        let mut zip = zip::ZipWriter::new(file);
        let mut files = 0usize;
        let mut bytes = 0u64;
        add_dir_to_zip(&mut zip, &world_path, &world_path, &mut files, &mut bytes)?;
        let file = zip.finish().map_err(failed)?;
        file.sync_all().map_err(failed)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        failed(e)
    })?;
    let size_bytes = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    Ok(WorldBackupSummary {
        id: backup_id,
        world_directory: world_dir.to_owned(),
        created_at_ms: now_ms,
        size_bytes,
        label: clean_label.map(|s| s.replace('_', " ")),
    })
}

/// Deletes a single backup ZIP file for `world_dir`.
pub fn delete_backup(instance_root: &Path, world_dir: &str, backup_id: &str) -> Result<(), WorldBackupError> {
    validate_world_dir(world_dir)?;
    if !valid_backup_id(backup_id) {
        return Err(WorldBackupError("Invalid backup ID.".into()));
    }
    let dir = backups_root(instance_root, world_dir);
    let path = dir.join(format!("{backup_id}.zip"));
    check_no_reparse(&path)?;
    fs::remove_file(&path).map_err(failed)?;
    // Clean up empty backup folders best-effort.
    let _ = fs::remove_dir(&dir);
    let _ = fs::remove_dir(backups_container(instance_root));
    Ok(())
}

fn validate_archive_entry_path(name: &str) -> Result<PathBuf, WorldBackupError> {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains(':') || name.contains('\0') {
        return Err(WorldBackupError("Backup archive contains an unsafe path.".into()));
    }
    let mut rel = PathBuf::new();
    for segment in name.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(WorldBackupError("Backup archive contains a path traversal segment.".into()));
        }
        rel.push(segment);
    }
    Ok(rel)
}

/// Restores a world backup atomically via private staging, automatically saving a `pre_restore` safety backup of the
/// current world first.
pub fn restore_backup(
    instance_root: &Path,
    saves_dir: &Path,
    world_dir: &str,
    backup_id: &str,
) -> Result<Option<WorldBackupSummary>, WorldBackupError> {
    validate_world_dir(world_dir)?;
    if !valid_backup_id(backup_id) {
        return Err(WorldBackupError("Invalid backup ID.".into()));
    }

    let archive_path = backups_root(instance_root, world_dir).join(format!("{backup_id}.zip"));
    let archive_meta = check_no_reparse(&archive_path)?;
    if !archive_meta.is_file() {
        return Err(WorldBackupError("The selected world backup no longer exists.".into()));
    }

    fs::create_dir_all(saves_dir).map_err(failed)?;
    let target_world = saves_dir.join(world_dir);
    let pre_restore_backup = if target_world.exists() {
        check_no_reparse(&target_world)?;
        Some(create_backup(instance_root, saves_dir, world_dir, Some("pre_restore"))?)
    } else {
        None
    };

    let container = backups_container(instance_root);
    fs::create_dir_all(&container).map_err(failed)?;
    let nonce = next_nonce();
    let staging = container.join(format!(".restore-{nonce}"));
    fs::create_dir_all(&staging).map_err(failed)?;

    let extract_res = (|| -> Result<(), WorldBackupError> {
        let file = File::open(&archive_path).map_err(failed)?;
        let mut archive = zip::ZipArchive::new(file).map_err(failed)?;
        if archive.len() > MAX_WORLD_FILES {
            return Err(WorldBackupError("Backup archive contains too many entries.".into()));
        }
        let mut total_bytes = 0u64;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(failed)?;
            let name = entry.name().to_owned();
            if entry.is_dir() {
                continue;
            }
            let rel = validate_archive_entry_path(&name)?;
            let dest = staging.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(failed)?;
            }
            let mut out = File::create(&dest).map_err(failed)?;
            let mut limited = (&mut entry).take(MAX_WORLD_BYTES.saturating_sub(total_bytes) + 1);
            let copied = io::copy(&mut limited, &mut out).map_err(failed)?;
            total_bytes = total_bytes.saturating_add(copied);
            if total_bytes > MAX_WORLD_BYTES {
                return Err(WorldBackupError("Backup archive exceeds the safe restore size limit.".into()));
            }
        }
        Ok(())
    })();

    if let Err(err) = extract_res {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let old_aside = container.join(format!(".old-{nonce}"));
    let moved_old = if target_world.exists() {
        fs::rename(&target_world, &old_aside).map_err(|e| {
            let _ = fs::remove_dir_all(&staging);
            failed(e)
        })?;
        true
    } else {
        false
    };

    if let Err(err) = fs::rename(&staging, &target_world) {
        if moved_old {
            let _ = fs::rename(&old_aside, &target_world);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(failed(err));
    }
    if moved_old {
        let _ = fs::remove_dir_all(&old_aside);
    }
    Ok(pre_restore_backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::temp_dir;

    #[test]
    fn create_list_restore_and_delete_world_backup() {
        let root = temp_dir("world-bk");
        let saves = root.join(".minecraft").join("saves");
        let world_dir = saves.join("MyWorld");
        fs::create_dir_all(&world_dir).unwrap();
        fs::write(world_dir.join("level.dat"), b"original-level").unwrap();
        fs::write(world_dir.join("session.lock"), b"lock-ignored").unwrap();

        let created = create_backup(&root, &saves, "MyWorld", Some("Before Dragon")).unwrap();
        assert_eq!(created.label.as_deref(), Some("Before Dragon"));
        assert!(created.size_bytes > 0);

        let listed = list_backups(&root, "MyWorld").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);

        // Mutate world and restore.
        fs::write(world_dir.join("level.dat"), b"damaged-level").unwrap();
        let pre_restore = restore_backup(&root, &saves, "MyWorld", &created.id).unwrap();
        assert!(pre_restore.is_some());
        assert_eq!(fs::read(world_dir.join("level.dat")).unwrap(), b"original-level");
        assert!(!world_dir.join("session.lock").exists());

        // Pre-restore safety backup was also created.
        assert_eq!(list_backups(&root, "MyWorld").unwrap().len(), 2);

        delete_backup(&root, "MyWorld", &created.id).unwrap();
        assert_eq!(list_backups(&root, "MyWorld").unwrap().len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_traversal_in_world_names_and_zip_entries() {
        assert!(validate_world_dir("../escape").is_err());
        assert!(validate_world_dir("a/b").is_err());
        assert!(validate_world_dir(".hidden").is_err());
        assert!(validate_world_dir("C:drive").is_err());
        assert!(validate_archive_entry_path("../level.dat").is_err());
        assert!(validate_archive_entry_path("/etc/passwd").is_err());
        assert!(validate_archive_entry_path("region\\r.0.0.mca").is_err());
        assert!(validate_archive_entry_path("region/r.0.0.mca").is_ok());
    }
}
