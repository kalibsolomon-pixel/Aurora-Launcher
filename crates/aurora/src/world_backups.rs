//! Explicit, lock-safe local ZIP backups and atomic restores for singleplayer worlds.
//!
//! Backups live under `<instance_root>/.world-backups/<world_dir>/<backup_id>.zip`.
//! Worlds are never mutated while Minecraft is running; restores automatically snapshot the current world first,
//! stage extraction in a private directory under `.world-backups/`, move the existing world aside as a safety copy,
//! promote the restored tree, and remove the old copy only after promotion succeeds.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{checked_directory, checked_metadata, is_link, mutation_id, safe_component};

static WORLD_BACKUP_LOCK: Mutex<()> = Mutex::new(());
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

fn validate_world_dir(world_dir: &str) -> Result<(), WorldBackupError> {
    if world_dir.starts_with('.') || world_dir.len() > 128 || !safe_component(world_dir) {
        return Err(WorldBackupError(format!("Invalid world folder name '{world_dir}'.")));
    }
    Ok(())
}

fn prepare_directory(path: &Path) -> Result<(), WorldBackupError> {
    if !checked_directory(path).map_err(failed)? {
        fs::create_dir_all(path).map_err(failed)?;
        checked_directory(path).map_err(failed)?;
    }
    Ok(())
}

/// `saves_dir` is the real, link-free saves folder. The caller proves it belongs to the instance: its own
/// `.minecraft/saves`, or the synced store a sync group links that folder to.
fn validate_saves_path(saves_dir: &Path) -> Result<(), WorldBackupError> {
    checked_directory(saves_dir).map_err(failed)?;
    Ok(())
}

fn open_world_lock(world: &Path) -> Result<Option<File>, WorldBackupError> {
    let path = world.join("session.lock");
    let Some(meta) = checked_metadata(&path).map_err(failed)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(failed("The world's session.lock is not a regular file."));
    }
    // Windows and Minecraft both use byte-range locks. Keep the handle until the operation completes.
    let file = OpenOptions::new().read(true).write(true).open(path).map_err(failed)?;
    file.try_lock()
        .map_err(|_| failed("Close Minecraft before backing up or restoring this world."))?;
    Ok(Some(file))
}

fn is_session_lock(relative: &Path) -> bool {
    relative == Path::new("session.lock")
        || (cfg!(windows) && relative.as_os_str().eq_ignore_ascii_case("session.lock"))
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
    if !checked_directory(&dir).map_err(failed)? {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir).map_err(failed)?.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_link(&meta) || !meta.is_file() {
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
    out.truncate(MAX_BACKUPS_LISTED);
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
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    for entry in fs::read_dir(current).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        let relative = path.strip_prefix(root).map_err(failed)?;
        if is_session_lock(relative) {
            continue;
        }
        let meta = fs::symlink_metadata(&path).map_err(failed)?;
        if is_link(&meta) || (!meta.is_dir() && !meta.is_file()) {
            return Err(failed("Worlds containing links, junctions or special files cannot be backed up."));
        }
        let names: Vec<_> = relative
            .iter()
            .map(|part| {
                part.to_str()
                    .filter(|part| safe_component(part))
                    .ok_or_else(|| failed("Unsafe world path"))
            })
            .collect::<Result<_, _>>()?;
        if names.len() > 128 {
            return Err(failed("The world contains a directory nested too deeply."));
        }
        let name = names.join("/");
        *files += 1;
        if *files > MAX_WORLD_FILES || meta.len() > MAX_WORLD_BYTES - *bytes {
            return Err(failed("This world exceeds the 50,000-entry / 4 GiB backup limit."));
        }
        if meta.is_dir() {
            zip.add_directory(name, opts).map_err(failed)?;
            add_dir_to_zip(zip, root, &path, files, bytes)?;
        } else {
            zip.start_file(name, opts).map_err(failed)?;
            let src = File::open(&path).map_err(failed)?;
            let copied = io::copy(&mut src.take(meta.len() + 1), zip).map_err(failed)?;
            if copied != meta.len() {
                return Err(failed("A world file changed size during backup. Close Minecraft and try again."));
            }
            *bytes += copied;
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
    let _guard = WORLD_BACKUP_LOCK.lock().map_err(failed)?;
    validate_world_dir(world_dir)?;
    validate_saves_path(saves_dir)?;
    let world = saves_dir.join(world_dir);
    if !checked_directory(&world).map_err(failed)? {
        return Err(failed("That singleplayer world folder was not found."));
    }
    let _session = open_world_lock(&world)?;
    write_backup(instance_root, &world, world_dir, label)
}

fn write_backup(
    instance_root: &Path,
    world_path: &Path,
    world_dir: &str,
    label: Option<&str>,
) -> Result<WorldBackupSummary, WorldBackupError> {
    let out_dir = backups_root(instance_root, world_dir);
    prepare_directory(&out_dir)?;

    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let clean_label = sanitize_label(label);
    let mut backup_id = match &clean_label {
        Some(lbl) => format!("{now_ms}_{lbl}"),
        None => format!("{now_ms}"),
    };
    let mut suffix = 1u32;
    while checked_metadata(&out_dir.join(format!("{backup_id}.zip"))).map_err(failed)?.is_some() {
        backup_id = match &clean_label {
            Some(lbl) => format!("{now_ms}-{suffix}_{lbl}"),
            None => format!("{now_ms}-{suffix}"),
        };
        suffix += 1;
    }

    let final_path = out_dir.join(format!("{backup_id}.zip"));
    let tmp_path = out_dir.join(format!(".tmp-{}.zip", mutation_id()));

    let file = File::create_new(&tmp_path).map_err(failed)?;
    let write_res = (move || -> Result<(), WorldBackupError> {
        let mut zip = zip::ZipWriter::new(file);
        let mut files = 0usize;
        let mut bytes = 0u64;
        add_dir_to_zip(&mut zip, world_path, world_path, &mut files, &mut bytes)?;
        let file = zip.finish().map_err(failed)?;
        file.sync_all().map_err(failed)
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    let publish = (|| {
        read_archive(&tmp_path, None)?;
        let size = fs::metadata(&tmp_path).map_err(failed)?.len();
        fs::rename(&tmp_path, &final_path).map_err(failed)?;
        Ok(size)
    })();
    if publish.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    let size_bytes = publish?;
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
    let _guard = WORLD_BACKUP_LOCK.lock().map_err(failed)?;
    validate_world_dir(world_dir)?;
    if !valid_backup_id(backup_id) {
        return Err(WorldBackupError("Invalid backup ID.".into()));
    }
    let dir = backups_root(instance_root, world_dir);
    let path = dir.join(format!("{backup_id}.zip"));
    if !checked_metadata(&path).map_err(failed)?.is_some_and(|meta| meta.is_file()) {
        return Err(failed("The selected backup is not a regular file."));
    }
    fs::remove_file(&path).map_err(failed)?;
    // Clean up empty backup folders best-effort.
    let _ = fs::remove_dir(&dir);
    let _ = fs::remove_dir(backups_container(instance_root));
    Ok(())
}

fn validate_archive_entry_path(name: &str) -> Result<PathBuf, WorldBackupError> {
    let mut rel = PathBuf::new();
    for (index, segment) in name.split('/').enumerate() {
        if index >= 128 || !safe_component(segment) {
            return Err(failed("Backup archive contains an unsafe path."));
        }
        rel.push(segment);
    }
    Ok(rel)
}

/// Read every file to EOF so ZIP size and CRC errors are detected before publishing or swapping a world.
fn read_archive(path: &Path, staging: Option<&Path>) -> Result<(), WorldBackupError> {
    let file = File::open(path).map_err(failed)?;
    let mut archive = zip::ZipArchive::new(file).map_err(failed)?;
    if archive.len() > MAX_WORLD_FILES {
        return Err(failed("Backup archive contains too many entries."));
    }
    let mut remaining = MAX_WORLD_BYTES;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(failed)?;
        let name = std::str::from_utf8(entry.name_raw()).map_err(failed)?;
        let rel = validate_archive_entry_path(name.strip_suffix('/').unwrap_or(name))?;
        if entry.is_symlink() {
            return Err(failed("Backup archive contains a symbolic link."));
        }
        let size = entry.size();
        if size > remaining {
            return Err(failed("Backup archive exceeds the safe restore size limit."));
        }
        if entry.is_dir() {
            if size != 0 {
                return Err(failed("Backup directory unexpectedly contains data."));
            }
            if let Some(staging) = staging {
                fs::create_dir_all(staging.join(rel)).map_err(failed)?;
            }
            continue;
        }
        let mut limited = (&mut entry).take(size + 1);
        let copied = if let Some(staging) = staging
            && !is_session_lock(&rel)
        {
            let dest = staging.join(rel);
            fs::create_dir_all(dest.parent().expect("validated relative archive path")).map_err(failed)?;
            let mut out = File::create_new(dest).map_err(failed)?;
            let copied = io::copy(&mut limited, &mut out).map_err(failed)?;
            out.sync_all().map_err(failed)?;
            copied
        } else {
            io::copy(&mut limited, &mut io::sink()).map_err(failed)?
        };
        if copied != size {
            return Err(failed("Backup archive contains a file with an incorrect size."));
        }
        remaining -= copied;
    }
    if let Some(staging) = staging
        && !staging.join("level.dat").is_file()
    {
        return Err(failed("The selected backup does not contain a world level.dat file."));
    }
    Ok(())
}

/// Restores a world backup atomically via private staging, automatically saving a `pre_restore` safety backup of the
/// current world first.
pub fn restore_backup(
    instance_root: &Path,
    saves_dir: &Path,
    world_dir: &str,
    backup_id: &str,
) -> Result<Option<WorldBackupSummary>, WorldBackupError> {
    let _guard = WORLD_BACKUP_LOCK.lock().map_err(failed)?;
    validate_world_dir(world_dir)?;
    validate_saves_path(saves_dir)?;
    if !valid_backup_id(backup_id) {
        return Err(WorldBackupError("Invalid backup ID.".into()));
    }

    let backup_dir = backups_root(instance_root, world_dir);
    let archive_path = backup_dir.join(format!("{backup_id}.zip"));
    if !checked_metadata(&archive_path).map_err(failed)?.is_some_and(|meta| meta.is_file()) {
        return Err(failed("The selected world backup is not a regular file."));
    }

    prepare_directory(saves_dir)?;
    let target_world = saves_dir.join(world_dir);
    let old_aside = backup_dir.join(".restore-original");
    let mut target_exists = checked_directory(&target_world).map_err(failed)?;
    if checked_directory(&old_aside).map_err(failed)? {
        if target_exists {
            return Err(failed(format!(
                "An earlier restore left the original world at '{}'. Move it to a safe location before restoring again.",
                old_aside.display()
            )));
        }
        fs::rename(&old_aside, &target_world).map_err(failed)?;
        target_exists = true;
    }
    let mut session = if target_exists {
        open_world_lock(&target_world)?
    } else {
        None
    };
    let staging = backup_dir.join(format!(".restore-{}", mutation_id()));
    fs::create_dir(&staging).map_err(failed)?;

    let result = (|| {
        read_archive(&archive_path, Some(&staging))?;
        let safety = if target_exists {
            Some(write_backup(instance_root, &target_world, world_dir, Some("pre_restore"))?)
        } else {
            None
        };
        // Windows cannot move a directory while a child file handle is open.
        drop(session.take());
        if target_exists {
            fs::rename(&target_world, &old_aside).map_err(failed)?;
        }
        if let Err(err) = fs::rename(&staging, &target_world) {
            if target_exists && let Err(recovery_error) = fs::rename(&old_aside, &target_world) {
                return Err(failed(format!(
                    "{err}. The original world remains at '{}': {recovery_error}",
                    old_aside.display()
                )));
            }
            return Err(failed(err));
        }
        Ok(safety)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    } else if target_exists {
        // The original was moved only after a complete CRC-checked safety backup was published.
        if let Err(err) = fs::remove_dir_all(&old_aside) {
            log::warn!("Could not remove the previous world after restore: {err}");
        }
    }
    result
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
        fs::write(world_dir.join("other-session.lock"), b"ordinary-file").unwrap();
        fs::create_dir(world_dir.join("empty")).unwrap();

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
        assert_eq!(fs::read(world_dir.join("other-session.lock")).unwrap(), b"ordinary-file");
        assert!(world_dir.join("empty").is_dir());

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
        assert!(validate_archive_entry_path("region/.. /outside").is_err());
        #[cfg(windows)]
        assert!(validate_archive_entry_path("region/NUL.dat").is_err());
    }

    #[test]
    fn a_locked_world_is_preserved() {
        let root = temp_dir("world-locked");
        let saves = root.join(".minecraft").join("saves");
        let world = saves.join("World");
        fs::create_dir_all(&world).unwrap();
        fs::write(world.join("level.dat"), b"original").unwrap();
        fs::write(world.join("session.lock"), b"").unwrap();
        let backup = create_backup(&root, &saves, "World", None).unwrap();
        let session = open_world_lock(&world).unwrap();
        assert!(create_backup(&root, &saves, "World", None).is_err());
        assert!(restore_backup(&root, &saves, "World", &backup.id).is_err());
        assert_eq!(fs::read(world.join("level.dat")).unwrap(), b"original");
        assert_eq!(list_backups(&root, "World").unwrap().len(), 1);
        drop(session);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_bad_zip_never_moves_the_original_and_interrupted_restore_can_retry() {
        let root = temp_dir("world-restore-retry");
        let saves = root.join(".minecraft").join("saves");
        let world = saves.join("World");
        fs::create_dir_all(&world).unwrap();
        fs::write(world.join("level.dat"), b"original").unwrap();
        let backup = create_backup(&root, &saves, "World", None).unwrap();
        let backup_dir = backups_root(&root, "World");
        fs::write(backup_dir.join("bad.zip"), b"broken archive").unwrap();
        assert!(restore_backup(&root, &saves, "World", "bad").is_err());
        assert_eq!(fs::read(world.join("level.dat")).unwrap(), b"original");
        assert_eq!(fs::read_dir(&backup_dir).unwrap().count(), 2);

        fs::rename(&world, backup_dir.join(".restore-original")).unwrap();
        restore_backup(&root, &saves, "World", &backup.id).unwrap();
        assert_eq!(fs::read(world.join("level.dat")).unwrap(), b"original");
        fs::remove_dir_all(&root).unwrap();
    }
}
