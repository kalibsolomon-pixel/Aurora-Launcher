//! Lightweight restore points for an instance's `mods/` and `config/` folders.
//!
//! Restore points live under `<instance_root>/.restore-points/`:
//!
//! - `points/<id>.json` is a manifest of every captured file's relative path, size and SHA-256.
//! - `objects/<sha256>` holds one copy of each distinct file, shared by every manifest that references it. Mod JARs
//!   are hard-linked when the volume allows (they are replaced, never edited in place), everything else is copied.
//!
//! Only `mods/` and `config/` are captured. Worlds, logs and crash reports are never read or written here; worlds
//! have their own backups (`world_backups`). A folder that is a link (a sync group's shared `config/`) is skipped and
//! never replaced. Restoring verifies every object's digest while staging, refuses while the game runs, keeps a
//! `Before restore` point of the current state, and swaps each folder in with a rename so a failure rolls back.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{checked_directory, checked_metadata, is_link, mutation_id, safe_component};

static RESTORE_POINT_LOCK: Mutex<()> = Mutex::new(());

/// The game folders a restore point captures. Nothing else in the instance is read or changed.
pub const CAPTURED_TREES: [&str; 2] = ["mods", "config"];
/// Restore points kept per instance in each category (manual and automatic); the oldest are pruned with their unreferenced objects.
pub const MAX_RESTORE_POINTS: usize = 10;
const MAX_FILES: usize = 20_000;
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_DEPTH: usize = 32;
const SCHEMA_VERSION: u32 = 1;
const CONTAINER_DIR_NAME: &str = ".restore-points";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RestorePointError(pub String);

fn failed(error: impl std::fmt::Display) -> RestorePointError {
    RestorePointError(format!("Restore point failed: {error}"))
}

/// Why a restore point was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreReason {
    Manual,
    BeforeAuroraUpdate,
    BeforeModBisect,
    BeforeRestore,
}

impl RestoreReason {
    pub const fn is_automatic(self) -> bool {
        !matches!(self, RestoreReason::Manual)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub id: String,
    pub created_at_ms: u64,
    pub reason: RestoreReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `mods/...` and `config/...` paths, `/`-separated.
    pub files: BTreeMap<String, FileRecord>,
    /// Captured folders that were missing (restored as empty folders).
    #[serde(default)]
    pub empty_trees: Vec<String>,
    /// Folders that were links and were left alone (never captured or replaced).
    #[serde(default)]
    pub skipped_trees: Vec<String>,
}

impl Manifest {
    fn total_bytes(&self) -> u64 {
        self.files.values().map(|file| file.size).sum()
    }

    fn captured_trees(&self) -> impl Iterator<Item = &'static str> + '_ {
        CAPTURED_TREES
            .into_iter()
            .filter(|tree| !self.skipped_trees.iter().any(|skipped| skipped == tree))
    }
}

/// Changes between two sets of files: what a restore adds back, removes and replaces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreDiff {
    /// In the restore point but missing now.
    pub added: Vec<String>,
    /// Present now but not in the restore point.
    pub removed: Vec<String>,
    /// Present in both with different contents.
    pub changed: Vec<String>,
}

impl RestoreDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePointSummary {
    pub id: String,
    pub created_at_ms: u64,
    pub reason: RestoreReason,
    pub label: Option<String>,
    pub file_count: usize,
    pub total_bytes: u64,
    /// The change from the previous (older) restore point; `None` for the oldest.
    pub delta_from_previous: Option<RestoreDiff>,
    pub skipped_trees: Vec<String>,
}

fn summarize(manifest: &Manifest, previous: Option<&Manifest>) -> RestorePointSummary {
    RestorePointSummary {
        id: manifest.id.clone(),
        created_at_ms: manifest.created_at_ms,
        reason: manifest.reason,
        label: manifest.label.clone(),
        file_count: manifest.files.len(),
        total_bytes: manifest.total_bytes(),
        delta_from_previous: previous.map(|previous| diff_files(&previous.files, &manifest.files)),
        skipped_trees: manifest.skipped_trees.clone(),
    }
}

/// The changes that turn `current` into `target`.
pub fn diff_files(current: &BTreeMap<String, FileRecord>, target: &BTreeMap<String, FileRecord>) -> RestoreDiff {
    let mut diff = RestoreDiff::default();
    for (path, record) in target {
        match current.get(path) {
            None => diff.added.push(path.clone()),
            Some(existing) if existing != record => diff.changed.push(path.clone()),
            Some(_) => {},
        }
    }
    diff.removed = current.keys().filter(|path| !target.contains_key(*path)).cloned().collect();
    diff
}

fn container(instance_root: &Path) -> PathBuf {
    instance_root.join(CONTAINER_DIR_NAME)
}

fn points_dir(instance_root: &Path) -> PathBuf {
    container(instance_root).join("points")
}

fn objects_dir(instance_root: &Path) -> PathBuf {
    container(instance_root).join("objects")
}

fn valid_point_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sanitize_label(label: Option<&str>) -> Option<String> {
    let cleaned: String = label?.trim().chars().filter(|c| !c.is_control()).take(48).collect();
    let cleaned = cleaned.trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Validates a manifest path: a captured tree followed by safe, non-traversing components.
pub fn validate_relative_path(path: &str) -> Result<PathBuf, RestorePointError> {
    let mut segments = path.split('/');
    let tree = segments.next().unwrap_or_default();
    if !CAPTURED_TREES.contains(&tree) {
        return Err(RestorePointError(format!("Restore point path '{path}' is outside mods/ and config/.")));
    }
    let mut relative = PathBuf::from(tree);
    let mut depth = 0;
    for segment in segments {
        depth += 1;
        if depth > MAX_DEPTH || segment == "." || segment == ".." || !safe_component(segment) {
            return Err(RestorePointError(format!("Restore point path '{path}' is unsafe.")));
        }
        relative.push(segment);
    }
    if depth == 0 {
        return Err(RestorePointError(format!("Restore point path '{path}' names a folder, not a file.")));
    }
    Ok(relative)
}

/// The game directory must be a link-free folder inside the instance.
fn validate_game_dir(instance_root: &Path, game_dir: &Path) -> Result<(), RestorePointError> {
    if !game_dir.starts_with(instance_root) || game_dir == instance_root {
        return Err(RestorePointError("The game folder is outside the instance's folder.".into()));
    }
    if !checked_directory(game_dir).map_err(failed)? {
        return Err(RestorePointError("The instance's game folder was not found.".into()));
    }
    Ok(())
}

fn prepare_directory(path: &Path) -> Result<(), RestorePointError> {
    if !checked_directory(path).map_err(failed)? {
        fs::create_dir_all(path).map_err(failed)?;
        checked_directory(path).map_err(failed)?;
    }
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn hash_file(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

/// What one walk of a captured tree found.
enum TreeState {
    Missing,
    Link,
    Files(Vec<(String, PathBuf, u64)>),
}

/// Lists regular files under `<game_dir>/<tree>`. Links, special files and unsafe names inside the tree are reported
/// as errors when `strict`, otherwise skipped.
fn walk_tree(game_dir: &Path, tree: &str, strict: bool) -> Result<TreeState, RestorePointError> {
    let root = game_dir.join(tree);
    match fs::symlink_metadata(&root) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(TreeState::Missing),
        Err(err) => return Err(failed(err)),
        Ok(meta) if is_link(&meta) => return Ok(TreeState::Link),
        Ok(meta) if !meta.is_dir() => return Err(RestorePointError(format!("'{tree}' is not a folder."))),
        Ok(_) => {},
    }
    let mut files = Vec::new();
    let mut pending = vec![(root.clone(), tree.to_owned(), 0usize)];
    while let Some((dir, prefix, depth)) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(failed)?;
            let name = entry.file_name();
            let name = match name.to_str() {
                Some(name) if safe_component(name) && name != "." && name != ".." => name.to_owned(),
                _ if strict => {
                    return Err(RestorePointError(format!(
                        "'{}' has a file name Aurora can't restore safely.",
                        path.display()
                    )));
                },
                _ => continue,
            };
            let relative = format!("{prefix}/{name}");
            if is_link(&meta) || (!meta.is_dir() && !meta.is_file()) {
                if strict {
                    return Err(RestorePointError(format!(
                        "'{relative}' is a link or special file. Move it out of the folder before restoring."
                    )));
                }
                continue;
            }
            if meta.is_dir() {
                if depth + 1 >= MAX_DEPTH {
                    return Err(RestorePointError(format!("'{relative}' is nested too deeply.")));
                }
                pending.push((path, relative, depth + 1));
            } else {
                files.push((relative, path, meta.len()));
                if files.len() > MAX_FILES {
                    return Err(RestorePointError("The mods and config folders contain too many files.".into()));
                }
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(TreeState::Files(files))
}

fn is_mod_archive(relative: &str) -> bool {
    let lower = relative.to_ascii_lowercase();
    lower.starts_with("mods/") && (lower.ends_with(".jar") || lower.ends_with(".jar.disabled"))
}

/// Stores `source` as `objects/<digest>` unless an object of the same size is already there. The stored bytes are
/// verified against `digest`, so a file that changed between hashing and storing is never recorded under a wrong name.
fn store_object(
    objects: &Path,
    source: &Path,
    digest: &str,
    size: u64,
    prefer_link: bool,
) -> Result<(), RestorePointError> {
    let object = objects.join(digest);
    if let Some(meta) = checked_metadata(&object).map_err(failed)? {
        if meta.is_file() && meta.len() == size {
            return Ok(());
        }
        fs::remove_file(&object).map_err(failed)?;
    }
    let staging = objects.join(format!(".tmp-{}", mutation_id()));
    let linked = prefer_link && fs::hard_link(source, &staging).is_ok();
    if !linked {
        let copied = fs::copy(source, &staging);
        if let Err(err) = copied {
            let _ = fs::remove_file(&staging);
            return Err(failed(err));
        }
    }
    let verified = hash_file(&staging).map_err(failed);
    if !matches!(&verified, Ok((stored, stored_size)) if stored == digest && *stored_size == size) {
        let _ = fs::remove_file(&staging);
        return Err(RestorePointError(
            "A file changed while the restore point was being taken. Close Minecraft and try again.".into(),
        ));
    }
    if let Err(err) = fs::rename(&staging, &object) {
        let _ = fs::remove_file(&staging);
        // Another capture stored the same object first.
        if !checked_metadata(&object).map_err(failed)?.is_some_and(|meta| meta.is_file()) {
            return Err(failed(err));
        }
    }
    Ok(())
}

fn write_manifest(instance_root: &Path, manifest: &Manifest) -> Result<(), RestorePointError> {
    let points = points_dir(instance_root);
    prepare_directory(&points)?;
    let bytes = serde_json::to_vec_pretty(manifest).map_err(failed)?;
    let staging = points.join(format!(".tmp-{}.json", mutation_id()));
    let result = (|| {
        let mut file = File::create_new(&staging)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&staging, points.join(format!("{}.json", manifest.id)))
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&staging);
        return Err(failed(err));
    }
    Ok(())
}

fn read_manifest(path: &Path) -> Option<Manifest> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_link(&meta) || !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    let manifest: Manifest = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let expected = path.file_stem()?.to_str()?;
    (manifest.schema_version == SCHEMA_VERSION && valid_point_id(&manifest.id) && manifest.id == expected)
        .then_some(manifest)
}

/// All readable manifests, oldest first.
fn load_manifests(instance_root: &Path) -> Result<Vec<Manifest>, RestorePointError> {
    let points = points_dir(instance_root);
    if !checked_directory(&points).map_err(failed)? {
        return Ok(Vec::new());
    }
    let mut manifests: Vec<Manifest> = fs::read_dir(&points)
        .map_err(failed)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .filter_map(|path| read_manifest(&path))
        .collect();
    manifests.sort_by(|a, b| a.created_at_ms.cmp(&b.created_at_ms).then_with(|| a.id.cmp(&b.id)));
    Ok(manifests)
}

fn load_manifest(instance_root: &Path, id: &str) -> Result<Manifest, RestorePointError> {
    if !valid_point_id(id) {
        return Err(RestorePointError("Invalid restore point ID.".into()));
    }
    read_manifest(&points_dir(instance_root).join(format!("{id}.json")))
        .ok_or_else(|| RestorePointError("That restore point no longer exists or can't be read.".into()))
}

/// Restore points for an instance, newest first, each with its change from the one before it.
pub fn list(instance_root: &Path) -> Result<Vec<RestorePointSummary>, RestorePointError> {
    let manifests = load_manifests(instance_root)?;
    let mut summaries: Vec<RestorePointSummary> = manifests
        .iter()
        .enumerate()
        .map(|(index, manifest)| summarize(manifest, index.checked_sub(1).map(|previous| &manifests[previous])))
        .collect();
    summaries.reverse();
    Ok(summaries)
}

fn capture_current(game_dir: &Path) -> Result<Manifest, RestorePointError> {
    let mut manifest = Manifest {
        schema_version: SCHEMA_VERSION,
        id: String::new(),
        created_at_ms: 0,
        reason: RestoreReason::Manual,
        label: None,
        files: BTreeMap::new(),
        empty_trees: Vec::new(),
        skipped_trees: Vec::new(),
    };
    for tree in CAPTURED_TREES {
        match walk_tree(game_dir, tree, false)? {
            TreeState::Missing => manifest.empty_trees.push(tree.to_owned()),
            TreeState::Link => manifest.skipped_trees.push(tree.to_owned()),
            TreeState::Files(files) => {
                for (relative, path, _) in files {
                    let (sha256, size) = hash_file(&path).map_err(failed)?;
                    manifest.files.insert(relative, FileRecord { sha256, size });
                }
            },
        }
    }
    Ok(manifest)
}

/// Takes a restore point of `<game_dir>/mods` and `<game_dir>/config`. An automatic point identical to the newest
/// existing point is not duplicated; that point is returned instead.
pub fn create(
    instance_root: &Path,
    game_dir: &Path,
    reason: RestoreReason,
    label: Option<&str>,
) -> Result<RestorePointSummary, RestorePointError> {
    let _guard = RESTORE_POINT_LOCK.lock().map_err(failed)?;
    create_locked(instance_root, game_dir, reason, label)
}

fn create_locked(
    instance_root: &Path,
    game_dir: &Path,
    reason: RestoreReason,
    label: Option<&str>,
) -> Result<RestorePointSummary, RestorePointError> {
    validate_game_dir(instance_root, game_dir)?;
    let existing = load_manifests(instance_root)?;
    let objects = objects_dir(instance_root);
    prepare_directory(&objects)?;

    let mut total = 0u64;
    let mut manifest = Manifest {
        schema_version: SCHEMA_VERSION,
        id: String::new(),
        created_at_ms: now_ms(),
        reason,
        label: sanitize_label(label),
        files: BTreeMap::new(),
        empty_trees: Vec::new(),
        skipped_trees: Vec::new(),
    };
    for tree in CAPTURED_TREES {
        match walk_tree(game_dir, tree, false)? {
            TreeState::Missing => manifest.empty_trees.push(tree.to_owned()),
            TreeState::Link => manifest.skipped_trees.push(tree.to_owned()),
            TreeState::Files(files) => {
                for (relative, path, len) in files {
                    total = total.saturating_add(len);
                    if total > MAX_TOTAL_BYTES {
                        return Err(RestorePointError("The mods and config folders exceed the 4 GiB limit.".into()));
                    }
                    let (sha256, size) = hash_file(&path).map_err(failed)?;
                    store_object(&objects, &path, &sha256, size, is_mod_archive(&relative))?;
                    manifest.files.insert(relative, FileRecord { sha256, size });
                }
            },
        }
    }

    if reason.is_automatic()
        && let Some(newest) = existing.last()
        && newest.files == manifest.files
        && newest.skipped_trees == manifest.skipped_trees
    {
        return Ok(summarize(newest, existing.len().checked_sub(2).map(|index| &existing[index])));
    }

    let mut id = format!("{}", manifest.created_at_ms);
    let mut suffix = 1;
    while existing.iter().any(|point| point.id == id)
        || checked_metadata(&points_dir(instance_root).join(format!("{id}.json")))
            .map_err(failed)?
            .is_some()
    {
        id = format!("{}-{suffix}", manifest.created_at_ms);
        suffix += 1;
    }
    manifest.id = id;
    write_manifest(instance_root, &manifest)?;
    let summary = summarize(&manifest, existing.last());
    if let Err(err) = prune_locked(instance_root, MAX_RESTORE_POINTS) {
        log::warn!("Could not prune old restore points: {err}");
    }
    Ok(summary)
}

/// Removes the oldest restore points beyond `keep` per category, then every object no manifest references, and stale temp files.
pub fn prune(instance_root: &Path, keep: usize) -> Result<usize, RestorePointError> {
    let _guard = RESTORE_POINT_LOCK.lock().map_err(failed)?;
    prune_locked(instance_root, keep)
}

fn prune_locked(instance_root: &Path, keep: usize) -> Result<usize, RestorePointError> {
    let manifests = load_manifests(instance_root)?;
    let mut remaining = [keep; 2];
    let (kept, expired): (Vec<_>, Vec<_>) = manifests.into_iter().rev().partition(|point| {
        let budget = &mut remaining[usize::from(point.reason.is_automatic())];
        let retain = *budget > 0;
        *budget = budget.saturating_sub(1);
        retain
    });
    let points = points_dir(instance_root);
    for manifest in &expired {
        fs::remove_file(points.join(format!("{}.json", manifest.id))).map_err(failed)?;
    }
    collect_garbage(instance_root, &kept)?;
    Ok(expired.len())
}

fn collect_garbage(instance_root: &Path, kept: &[Manifest]) -> Result<(), RestorePointError> {
    let referenced: HashSet<&str> = kept
        .iter()
        .flat_map(|manifest| manifest.files.values().map(|file| file.sha256.as_str()))
        .collect();
    let objects = objects_dir(instance_root);
    if !checked_directory(&objects).map_err(failed)? {
        return Ok(());
    }
    for entry in fs::read_dir(&objects).map_err(failed)?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if is_link(&meta) || !meta.is_file() {
            continue;
        }
        let stale_temp = name.starts_with(".tmp-");
        if stale_temp || (valid_digest(name) && !referenced.contains(name)) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

/// Deletes one restore point and the objects only it referenced.
pub fn delete(instance_root: &Path, id: &str) -> Result<(), RestorePointError> {
    let _guard = RESTORE_POINT_LOCK.lock().map_err(failed)?;
    load_manifest(instance_root, id)?;
    fs::remove_file(points_dir(instance_root).join(format!("{id}.json"))).map_err(failed)?;
    let remaining = load_manifests(instance_root)?;
    collect_garbage(instance_root, &remaining)
}

/// What restoring `id` would change in the instance right now.
pub fn diff_against_current(instance_root: &Path, game_dir: &Path, id: &str) -> Result<RestoreDiff, RestorePointError> {
    validate_game_dir(instance_root, game_dir)?;
    let manifest = load_manifest(instance_root, id)?;
    let mut current = capture_current(game_dir)?;
    // A folder the point skipped (a link) is never restored, so it can't change.
    current.files.retain(|path, _| {
        let tree = path.split('/').next().unwrap_or_default();
        !manifest.skipped_trees.iter().any(|skipped| skipped == tree)
    });
    let target: BTreeMap<String, FileRecord> = manifest
        .files
        .iter()
        .filter(|(path, _)| {
            let tree = path.split('/').next().unwrap_or_default();
            !current.skipped_trees.iter().any(|skipped| skipped == tree)
        })
        .map(|(path, record)| (path.clone(), record.clone()))
        .collect();
    Ok(diff_files(&current.files, &target))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub restored: RestorePointSummary,
    /// The automatic `Before restore` point of the state that was replaced.
    pub safety_point: Option<RestorePointSummary>,
    pub diff: RestoreDiff,
}

/// Copies an object into the staging tree, verifying its digest and size as it is read.
fn stage_object(objects: &Path, record: &FileRecord, destination: &Path) -> Result<(), RestorePointError> {
    if !valid_digest(&record.sha256) {
        return Err(RestorePointError("The restore point names an invalid file digest.".into()));
    }
    let object = objects.join(&record.sha256);
    if !checked_metadata(&object).map_err(failed)?.is_some_and(|meta| meta.is_file()) {
        return Err(RestorePointError("A file in this restore point is missing. It can't be restored.".into()));
    }
    let mut input = File::open(&object).map_err(failed)?.take(record.size + 1);
    let mut output = File::create_new(destination).map_err(failed)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = input.read(&mut buffer).map_err(failed)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        output.write_all(&buffer[..read]).map_err(failed)?;
        size += read as u64;
    }
    output.sync_all().map_err(failed)?;
    if size != record.size || hex::encode(hasher.finalize()) != record.sha256 {
        return Err(RestorePointError(
            "A file in this restore point is damaged (its SHA-256 doesn't match). It can't be restored.".into(),
        ));
    }
    Ok(())
}

/// Moves `from` to `to` and remembers how to undo it.
struct Swaps(Vec<(PathBuf, PathBuf)>);

impl Swaps {
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)?;
        self.0.push((from.to_owned(), to.to_owned()));
        Ok(())
    }

    fn undo(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        while let Some((from, to)) = self.0.pop() {
            if let Err(err) = fs::rename(&to, &from) {
                problems.push(format!("{} -> {}: {err}", to.display(), from.display()));
            }
        }
        problems
    }
}

/// Restores `id` into `<game_dir>/mods` and `<game_dir>/config`. `is_running` is asked before anything changes and
/// again just before the folders are swapped; while it is true nothing is touched.
pub fn restore(
    instance_root: &Path,
    game_dir: &Path,
    id: &str,
    is_running: impl Fn() -> bool,
) -> Result<RestoreOutcome, RestorePointError> {
    let running_error = || RestorePointError("Close Minecraft before restoring a restore point.".into());
    if is_running() {
        return Err(running_error());
    }
    let _guard = RESTORE_POINT_LOCK.lock().map_err(failed)?;
    validate_game_dir(instance_root, game_dir)?;
    let manifest = load_manifest(instance_root, id)?;
    let mut validated = Vec::with_capacity(manifest.files.len());
    for (path, record) in &manifest.files {
        let relative = validate_relative_path(path)?;
        let tree = path.split('/').next().unwrap_or_default();
        if manifest.skipped_trees.iter().any(|skipped| skipped == tree) {
            return Err(RestorePointError("The restore point is inconsistent.".into()));
        }
        validated.push((relative, record));
    }
    let trees: Vec<&str> = manifest.captured_trees().collect();
    for tree in &trees {
        match walk_tree(game_dir, tree, true)? {
            TreeState::Link => {
                return Err(RestorePointError(format!(
                    "'{tree}' is now shared through a sync group. Aurora won't replace a shared folder."
                )));
            },
            TreeState::Missing | TreeState::Files(_) => {},
        }
    }

    let container = container(instance_root);
    let objects = objects_dir(instance_root);
    let staging = container.join(format!(".staging-{}", mutation_id()));
    let aside = container.join(format!(".aside-{}", mutation_id()));
    fs::create_dir(&staging).map_err(failed)?;
    let cleanup = |path: &Path| {
        if path.starts_with(&container) && path != container && checked_directory(path).unwrap_or(false) {
            let _ = fs::remove_dir_all(path);
        }
    };

    let result = (|| {
        for tree in &trees {
            fs::create_dir(staging.join(tree)).map_err(failed)?;
        }
        for (relative, record) in &validated {
            let destination = staging.join(relative);
            fs::create_dir_all(destination.parent().expect("validated path has a tree")).map_err(failed)?;
            stage_object(&objects, record, &destination)?;
        }

        let diff = {
            let mut current = capture_current(game_dir)?;
            current
                .files
                .retain(|path, _| trees.iter().any(|tree| path.split('/').next() == Some(*tree)));
            diff_files(&current.files, &manifest.files)
        };
        let safety_point = if diff.is_empty() {
            None
        } else {
            Some(create_locked(instance_root, game_dir, RestoreReason::BeforeRestore, None)?)
        };

        if is_running() {
            return Err(running_error());
        }
        fs::create_dir(&aside).map_err(failed)?;
        let mut swaps = Swaps(Vec::new());
        let swapped = (|| {
            for tree in &trees {
                let live = game_dir.join(tree);
                if checked_directory(&live)? {
                    swaps.rename(&live, &aside.join(tree))?;
                }
                swaps.rename(&staging.join(tree), &live)?;
            }
            Ok::<_, io::Error>(())
        })();
        if let Err(err) = swapped {
            let problems = swaps.undo();
            if problems.is_empty() {
                return Err(failed(err));
            }
            return Err(RestorePointError(format!(
                "Restore failed ({err}) and could not be fully undone. The previous folders are in '{}': {}",
                aside.display(),
                problems.join("; ")
            )));
        }
        Ok((diff, safety_point))
    })();

    cleanup(&staging);
    match result {
        Ok((diff, safety_point)) => {
            cleanup(&aside);
            let manifests = load_manifests(instance_root)?;
            let index = manifests.iter().position(|point| point.id == manifest.id);
            let restored = match index {
                Some(index) => summarize(&manifests[index], index.checked_sub(1).map(|previous| &manifests[previous])),
                None => summarize(&manifest, None),
            };
            Ok(RestoreOutcome {
                restored,
                safety_point,
                diff,
            })
        },
        Err(err) => {
            // Only remove the aside folder when it is empty, i.e. every swap was undone.
            let _ = fs::remove_dir(&aside);
            Err(err)
        },
    }
}

/// Paths of every captured tree, for callers that report what a restore point covers.
pub fn captured_tree_names(summary: &RestorePointSummary) -> BTreeSet<&'static str> {
    CAPTURED_TREES
        .into_iter()
        .filter(|tree| !summary.skipped_trees.iter().any(|skipped| skipped == tree))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::temp_dir;

    struct Fixture {
        root: PathBuf,
        game: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = temp_dir(name);
            let game = root.join(".minecraft");
            fs::create_dir_all(game.join("mods")).unwrap();
            fs::create_dir_all(game.join("config").join("sodium")).unwrap();
            fs::create_dir_all(game.join("saves").join("World")).unwrap();
            fs::write(game.join("mods").join("aurora-1.0.0.jar"), b"aurora 1.0.0").unwrap();
            fs::write(game.join("mods").join("lithium.jar"), b"lithium").unwrap();
            fs::write(game.join("mods").join("old.jar.disabled"), b"old").unwrap();
            fs::write(game.join("config").join("aurora.json"), b"{\"hud\":true}").unwrap();
            fs::write(game.join("config").join("sodium").join("options.json"), b"{}").unwrap();
            fs::write(game.join("saves").join("World").join("level.dat"), b"world v1").unwrap();
            Self { root, game }
        }

        fn object_count(&self) -> usize {
            fs::read_dir(objects_dir(&self.root))
                .unwrap()
                .flatten()
                .filter(|entry| valid_digest(entry.file_name().to_str().unwrap()))
                .count()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn captures_only_mods_and_config_and_deduplicates_objects() {
        let fixture = Fixture::new("rp-capture");
        let first = create(&fixture.root, &fixture.game, RestoreReason::Manual, Some("  First  ")).unwrap();
        assert_eq!(first.file_count, 5);
        assert_eq!(first.label.as_deref(), Some("First"));
        assert_eq!(first.delta_from_previous, None);
        let manifest = load_manifest(&fixture.root, &first.id).unwrap();
        assert!(manifest.files.keys().all(|path| path.starts_with("mods/") || path.starts_with("config/")));
        assert!(manifest.files.contains_key("config/sodium/options.json"));
        assert_eq!(fixture.object_count(), 5);

        // A second point of the same files stores nothing new.
        fs::write(fixture.game.join("config").join("aurora.json"), b"{\"hud\":false}").unwrap();
        let second = create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap();
        assert_eq!(fixture.object_count(), 6);
        let delta = second.delta_from_previous.unwrap();
        assert_eq!(delta.changed, vec!["config/aurora.json".to_owned()]);
        assert!(delta.added.is_empty() && delta.removed.is_empty());

        // An automatic point identical to the newest one is not duplicated.
        let repeat = create(&fixture.root, &fixture.game, RestoreReason::BeforeAuroraUpdate, None).unwrap();
        assert_eq!(repeat.id, second.id);
        assert_eq!(list(&fixture.root).unwrap().len(), 2);
    }

    #[test]
    fn diff_reports_added_removed_and_changed_files() {
        let fixture = Fixture::new("rp-diff");
        let point = create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap();
        fs::remove_file(fixture.game.join("mods").join("lithium.jar")).unwrap();
        fs::write(fixture.game.join("mods").join("sodium.jar"), b"sodium").unwrap();
        fs::write(fixture.game.join("config").join("aurora.json"), b"changed").unwrap();
        let diff = diff_against_current(&fixture.root, &fixture.game, &point.id).unwrap();
        assert_eq!(diff.added, vec!["mods/lithium.jar".to_owned()]);
        assert_eq!(diff.removed, vec!["mods/sodium.jar".to_owned()]);
        assert_eq!(diff.changed, vec!["config/aurora.json".to_owned()]);
    }

    #[test]
    fn restore_brings_back_mods_and_config_and_never_touches_saves() {
        let fixture = Fixture::new("rp-restore");
        let point = create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap();

        fs::remove_file(fixture.game.join("mods").join("aurora-1.0.0.jar")).unwrap();
        fs::write(fixture.game.join("mods").join("aurora-1.1.0.jar"), b"aurora 1.1.0").unwrap();
        fs::write(fixture.game.join("config").join("aurora.json"), b"broken").unwrap();
        fs::create_dir(fixture.game.join("config").join("new")).unwrap();
        fs::write(fixture.game.join("config").join("new").join("x.toml"), b"x").unwrap();
        fs::write(fixture.game.join("saves").join("World").join("level.dat"), b"world v2").unwrap();
        fs::write(fixture.game.join("options.txt"), b"fov:90").unwrap();

        let outcome = restore(&fixture.root, &fixture.game, &point.id, || false).unwrap();
        assert_eq!(outcome.restored.id, point.id);
        assert_eq!(outcome.diff.added, vec!["mods/aurora-1.0.0.jar".to_owned()]);
        assert!(outcome.diff.removed.contains(&"mods/aurora-1.1.0.jar".to_owned()));
        assert!(outcome.diff.removed.contains(&"config/new/x.toml".to_owned()));
        let safety = outcome.safety_point.expect("a Before restore point");
        assert_eq!(safety.reason, RestoreReason::BeforeRestore);

        let mods = fixture.game.join("mods");
        assert_eq!(fs::read(mods.join("aurora-1.0.0.jar")).unwrap(), b"aurora 1.0.0");
        assert_eq!(fs::read(mods.join("old.jar.disabled")).unwrap(), b"old");
        assert!(!mods.join("aurora-1.1.0.jar").exists());
        assert_eq!(fs::read(fixture.game.join("config").join("aurora.json")).unwrap(), b"{\"hud\":true}");
        assert!(!fixture.game.join("config").join("new").exists());
        assert_eq!(fs::read(fixture.game.join("config").join("sodium").join("options.json")).unwrap(), b"{}");
        // Worlds and other game files are untouched.
        assert_eq!(fs::read(fixture.game.join("saves").join("World").join("level.dat")).unwrap(), b"world v2");
        assert_eq!(fs::read(fixture.game.join("options.txt")).unwrap(), b"fov:90");
        assert!(diff_against_current(&fixture.root, &fixture.game, &point.id).unwrap().is_empty());

        // The safety point undoes the restore.
        restore(&fixture.root, &fixture.game, &safety.id, || false).unwrap();
        assert_eq!(fs::read(mods.join("aurora-1.1.0.jar")).unwrap(), b"aurora 1.1.0");
        assert_eq!(fs::read(fixture.game.join("config").join("aurora.json")).unwrap(), b"broken");
        assert_eq!(fs::read(fixture.game.join("saves").join("World").join("level.dat")).unwrap(), b"world v2");
        // No staging or aside folders are left behind.
        let leftovers: Vec<_> = fs::read_dir(container(&fixture.root))
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn restore_refuses_while_running_and_changes_nothing() {
        let fixture = Fixture::new("rp-running");
        let point = create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap();
        fs::write(fixture.game.join("config").join("aurora.json"), b"current").unwrap();
        let error = restore(&fixture.root, &fixture.game, &point.id, || true).unwrap_err();
        assert!(error.0.contains("Close Minecraft"));
        assert_eq!(fs::read(fixture.game.join("config").join("aurora.json")).unwrap(), b"current");

        // The game starting between staging and the swap is caught by the second check.
        let calls = std::cell::Cell::new(0);
        let error = restore(&fixture.root, &fixture.game, &point.id, || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        })
        .unwrap_err();
        assert!(error.0.contains("Close Minecraft"));
        assert_eq!(fs::read(fixture.game.join("config").join("aurora.json")).unwrap(), b"current");
    }

    #[test]
    fn rejects_traversal_paths_and_tampered_objects() {
        for bad in [
            "../escape.jar",
            "mods/../../escape.jar",
            "saves/World/level.dat",
            "mods",
            "mods//x.jar",
            "mods/./x.jar",
            "config/a\\b.json",
            "/etc/passwd",
            "C:/Windows/x",
        ] {
            assert!(validate_relative_path(bad).is_err(), "{bad} should be rejected");
        }
        assert!(validate_relative_path("config/sodium/options.json").is_ok());

        let fixture = Fixture::new("rp-tamper");
        let point = create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap();
        let mut manifest = load_manifest(&fixture.root, &point.id).unwrap();
        let record = manifest.files.values().next().unwrap().clone();
        manifest.files.insert("saves/World/level.dat".into(), record);
        write_manifest(&fixture.root, &manifest).unwrap();
        fs::write(fixture.game.join("config").join("aurora.json"), b"current").unwrap();
        assert!(restore(&fixture.root, &fixture.game, &point.id, || false).is_err());
        assert_eq!(fs::read(fixture.game.join("saves").join("World").join("level.dat")).unwrap(), b"world v1");
        assert_eq!(fs::read(fixture.game.join("config").join("aurora.json")).unwrap(), b"current");

        // A damaged object fails verification during staging, before anything live moves.
        let fixture = Fixture::new("rp-damaged");
        let point = create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap();
        let manifest = load_manifest(&fixture.root, &point.id).unwrap();
        let digest = &manifest.files["config/aurora.json"].sha256;
        fs::write(objects_dir(&fixture.root).join(digest), b"{\"hud\":XXXX}").unwrap();
        fs::write(fixture.game.join("config").join("aurora.json"), b"current").unwrap();
        let error = restore(&fixture.root, &fixture.game, &point.id, || false).unwrap_err();
        assert!(error.0.contains("damaged"));
        assert_eq!(fs::read(fixture.game.join("config").join("aurora.json")).unwrap(), b"current");

        assert!(restore(&fixture.root, &fixture.game, "../points", || false).is_err());
        assert!(delete(&fixture.root, "..").is_err());
        let outside = fixture.root.parent().unwrap().join("elsewhere");
        assert!(create(&fixture.root, &outside, RestoreReason::Manual, None).is_err());
    }

    #[test]
    fn automatic_points_never_evict_manual_points() {
        let fixture = Fixture::new("rp-independent");
        let manual = create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap();
        for index in 0..=MAX_RESTORE_POINTS {
            fs::write(fixture.game.join("config/aurora.json"), index.to_string()).unwrap();
            create(&fixture.root, &fixture.game, RestoreReason::BeforeAuroraUpdate, None).unwrap();
        }
        let points = list(&fixture.root).unwrap();
        assert_eq!(points.len(), MAX_RESTORE_POINTS + 1);
        assert!(points.iter().any(|point| point.id == manual.id));
    }

    #[test]
    fn prunes_oldest_points_and_unreferenced_objects() {
        let fixture = Fixture::new("rp-prune");
        let config = fixture.game.join("config").join("aurora.json");
        let mut ids = Vec::new();
        for index in 0..(MAX_RESTORE_POINTS + 3) {
            fs::write(&config, format!("{{\"v\":{index}}}")).unwrap();
            ids.push(create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap().id);
        }
        let listed = list(&fixture.root).unwrap();
        assert_eq!(listed.len(), MAX_RESTORE_POINTS);
        assert_eq!(listed[0].id, *ids.last().unwrap());
        assert!(!listed.iter().any(|point| point.id == ids[0]));
        // Four unchanged files plus one config version per kept point.
        assert_eq!(fixture.object_count(), 4 + MAX_RESTORE_POINTS);

        delete(&fixture.root, &listed[0].id).unwrap();
        assert_eq!(list(&fixture.root).unwrap().len(), MAX_RESTORE_POINTS - 1);
        assert_eq!(fixture.object_count(), 4 + MAX_RESTORE_POINTS - 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_config_folder_is_skipped_and_never_replaced() {
        let fixture = Fixture::new("rp-linked");
        let shared = fixture.root.join("shared-config");
        fs::create_dir(&shared).unwrap();
        fs::write(shared.join("shared.json"), b"shared").unwrap();
        fs::remove_dir_all(fixture.game.join("config")).unwrap();
        std::os::unix::fs::symlink(&shared, fixture.game.join("config")).unwrap();
        let point = create(&fixture.root, &fixture.game, RestoreReason::Manual, None).unwrap();
        assert_eq!(point.skipped_trees, vec!["config".to_owned()]);
        assert_eq!(captured_tree_names(&point).into_iter().collect::<Vec<_>>(), vec!["mods"]);
        fs::write(fixture.game.join("mods").join("extra.jar"), b"extra").unwrap();
        restore(&fixture.root, &fixture.game, &point.id, || false).unwrap();
        assert!(!fixture.game.join("mods").join("extra.jar").exists());
        assert_eq!(fs::read(shared.join("shared.json")).unwrap(), b"shared");
    }
}
