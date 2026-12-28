//! Per-instance rollback storage for Aurora Client and Ephemera updates.
//!
//! Before replacing an installed Aurora Client or Ephemera JAR during an update, the previous JAR is hashed and saved
//! under `<instance_root>/.aurora-rollback/` with a schema-1 manifest (`rollback.json`). Rolling back re-verifies the
//! saved backup's SHA-256 before restoring it into `mods/`, removes only the updated product's JAR(s), and never
//! touches user mods or config.

use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Product, checked_directory, checked_metadata, jar, mutation_id, safe_component};

static ROLLBACK_LOCK: Mutex<()> = Mutex::new(());

pub const ROLLBACK_SCHEMA_VERSION: u32 = 1;
const ROLLBACK_DIR_NAME: &str = ".aurora-rollback";
const ROLLBACK_MANIFEST_NAME: &str = "rollback.json";
const MAX_MANIFEST_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RollbackProduct {
    Client,
    Ephemera,
}

impl From<Product> for RollbackProduct {
    fn from(product: Product) -> Self {
        match product {
            Product::Client => Self::Client,
            Product::Ephemera => Self::Ephemera,
        }
    }
}

impl From<RollbackProduct> for Product {
    fn from(product: RollbackProduct) -> Self {
        match product {
            RollbackProduct::Client => Self::Client,
            RollbackProduct::Ephemera => Self::Ephemera,
        }
    }
}

impl RollbackProduct {
    fn backup_file_name(self) -> &'static str {
        match self {
            Self::Client => "client-prev.jar",
            Self::Ephemera => "ephemera-prev.jar",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RollbackEntry {
    pub product: RollbackProduct,
    pub previous_version: String,
    pub updated_to_version: String,
    pub previous_file_name: String,
    pub previous_enabled: bool,
    pub previous_sha256: String,
    pub updated_file_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_sha256: Option<String>,
    pub backup_file_name: String,
    #[serde(default)]
    pub previous_pinned_loader: Option<String>,
    #[serde(default)]
    pub loader_was_changed: bool,
    pub saved_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RollbackManifest {
    schema_version: u32,
    entries: Vec<RollbackEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<(RollbackProduct, String)>,
}

#[derive(Debug, Clone)]
pub struct SaveRollbackParams {
    pub product: Product,
    pub previous_version: String,
    pub updated_to_version: String,
    pub previous_file_name: String,
    pub previous_enabled: bool,
    pub updated_file_name: String,
    pub previous_pinned_loader: Option<String>,
    pub loader_was_changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackApplied {
    pub product: Product,
    pub restored_version: String,
    pub removed_version: String,
    /// `Some(prev)` when the update changed `preferred_loader_version` and rollback should restore it.
    pub restore_pinned_loader: Option<Option<String>>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RollbackError(pub String);

fn rollback_dir(instance_root: &Path) -> PathBuf {
    instance_root.join(ROLLBACK_DIR_NAME)
}

fn manifest_path(instance_root: &Path) -> PathBuf {
    rollback_dir(instance_root).join(ROLLBACK_MANIFEST_NAME)
}

fn validate_mod_file_name(name: &str) -> Result<(), RollbackError> {
    if name.starts_with('.') || !safe_component(name) {
        return Err(RollbackError(format!("Unsafe mod filename '{name}'.")));
    }
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".jar") && !lower.ends_with(".jar.disabled") {
        return Err(RollbackError(format!("Unexpected mod filename '{name}'.")));
    }
    Ok(())
}

fn io_error(error: impl std::fmt::Display) -> RollbackError {
    RollbackError(error.to_string())
}

fn regular_file(path: &Path) -> Result<bool, RollbackError> {
    match checked_metadata(path).map_err(io_error)? {
        Some(meta) if meta.is_file() => Ok(true),
        Some(_) => Err(RollbackError(format!("'{}' is not a regular file.", path.display()))),
        None => Ok(false),
    }
}

fn validate_mods_dir(root: &Path, mods: &Path) -> Result<(), RollbackError> {
    if mods != root.join(".minecraft").join("mods") {
        return Err(RollbackError("The mods folder is outside the instance's managed location.".into()));
    }
    checked_directory(mods).map_err(io_error)?;
    Ok(())
}

fn backup_file_name(product: RollbackProduct, digest: &str) -> String {
    format!("{}-{digest}.jar", product.backup_file_name().trim_end_matches(".jar"))
}

fn matches_product(path: &Path, product: Product, version: &str) -> bool {
    jar::inspect_installed(path).is_some_and(|info| {
        let actual = info.version.trim_ascii();
        info.id == product.mod_id() && actual.strip_prefix('v').unwrap_or(actual) == version
    })
}

fn sha256_file(path: &Path) -> Result<[u8; 32], RollbackError> {
    if !regular_file(path)? {
        return Err(RollbackError(format!("'{}' is missing.", path.display())));
    }
    let mut file = fs::File::open(path)
        .map_err(|err| RollbackError(format!("Could not open '{}' for hashing: {err}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| RollbackError(format!("Could not read '{}': {err}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

fn copy_and_verify(from: &Path, to: &Path, expected_sha256: [u8; 32], replace: bool) -> Result<(), RollbackError> {
    if !regular_file(from)? {
        return Err(RollbackError(format!("'{}' is missing.", from.display())));
    }
    regular_file(to)?;
    let tmp = to.with_file_name(format!(".rollback-{}.tmp", mutation_id()));
    let mut source = fs::File::open(from).map_err(io_error)?;
    let output = fs::File::create_new(&tmp).map_err(io_error)?;
    let result = (move || -> Result<(), RollbackError> {
        let mut output = output;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = source.read(&mut buf).map_err(io_error)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            output.write_all(&buf[..n]).map_err(io_error)?;
        }
        if <[u8; 32]>::from(hasher.finalize()) != expected_sha256 {
            return Err(RollbackError("Copied rollback JAR failed SHA-256 verification.".into()));
        }
        output.sync_all().map_err(io_error)
    })();
    let result = result.and_then(|()| {
        if replace {
            fs::rename(&tmp, to).map_err(io_error)
        } else {
            fs::hard_link(&tmp, to).map_err(io_error)
        }
    });
    let _ = fs::remove_file(&tmp);
    result
}

fn load_manifest(instance_root: &Path) -> Result<Option<RollbackManifest>, RollbackError> {
    let path = manifest_path(instance_root);
    if !regular_file(&path)? {
        return Ok(None);
    }
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(RollbackError(format!("Could not read rollback manifest: {err}"))),
    };
    let mut text = String::new();
    file.take(MAX_MANIFEST_BYTES + 1).read_to_string(&mut text).map_err(io_error)?;
    if text.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(RollbackError("The rollback manifest is too large.".into()));
    }
    let manifest: RollbackManifest =
        serde_json::from_str(&text).map_err(|err| RollbackError(format!("Rollback manifest is malformed: {err}")))?;
    if manifest.schema_version != ROLLBACK_SCHEMA_VERSION {
        return Err(RollbackError(format!(
            "Unsupported rollback manifest schema {}.",
            manifest.schema_version
        )));
    }
    let mut products = Vec::new();
    for entry in &manifest.entries {
        validate_mod_file_name(&entry.previous_file_name)?;
        validate_mod_file_name(&entry.updated_file_name)?;
        let mut digest = [0u8; 32];
        if products.contains(&entry.product)
            || hex::decode_to_slice(&entry.previous_sha256, &mut digest).is_err()
            || entry
                .updated_sha256
                .as_ref()
                .is_some_and(|hash| hex::decode_to_slice(hash, &mut digest).is_err())
            || (entry.backup_file_name != entry.product.backup_file_name()
                && entry.backup_file_name != backup_file_name(entry.product, &entry.previous_sha256))
        {
            return Err(RollbackError("Rollback manifest contains an invalid or duplicate entry.".into()));
        }
        products.push(entry.product);
    }
    Ok(Some(manifest))
}

fn save_manifest(instance_root: &Path, manifest: &RollbackManifest) -> Result<(), RollbackError> {
    let path = manifest_path(instance_root);
    let tmp = path.with_file_name(format!(".rollback-{}.tmp", mutation_id()));
    let json = serde_json::to_vec_pretty(manifest).map_err(io_error)?;
    if json.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(RollbackError("The rollback manifest is too large.".into()));
    }
    let file = fs::File::create_new(&tmp).map_err(io_error)?;
    let result = (move || -> Result<(), RollbackError> {
        let mut file = file;
        file.write_all(&json).map_err(io_error)?;
        file.sync_all().map_err(io_error)
    })();
    let result = result.and_then(|()| fs::rename(&tmp, &path).map_err(io_error));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn consume_entry(instance_root: &Path, mut manifest: RollbackManifest, index: usize) -> Result<(), RollbackError> {
    let entry = manifest.entries.remove(index);
    save_manifest(instance_root, &manifest)?;
    remove_retired_backup(instance_root, &entry);
    if manifest.entries.is_empty() && manifest.skipped.is_empty() {
        fs::remove_file(manifest_path(instance_root)).map_err(io_error)?;
        let _ = fs::remove_dir(rollback_dir(instance_root));
    }
    Ok(())
}

fn remove_retired_backup(instance_root: &Path, entry: &RollbackEntry) {
    let path = rollback_dir(instance_root).join(&entry.backup_file_name);
    if matches!(regular_file(&path), Ok(true)) {
        let _ = fs::remove_file(path);
    }
}

/// Suppress only the release explicitly rolled back, until a different update is committed.
pub fn skipped_version(instance_root: &Path, product: Product) -> Result<Option<String>, RollbackError> {
    let target: RollbackProduct = product.into();
    Ok(load_manifest(instance_root)?.and_then(|m| {
        m.skipped.into_iter().find_map(|(p, version)| (p == target).then_some(version))
    }))
}

/// Loads all recorded rollback entries for an instance. Returns an empty list if none exist.
pub fn load(instance_root: &Path) -> Result<Vec<RollbackEntry>, RollbackError> {
    Ok(load_manifest(instance_root)?.map(|m| m.entries).unwrap_or_default())
}

/// Best-effort SHA-256 list of rollback backups on an instance, used when pruning the shared JAR cache.
pub fn referenced_sha256s(instance_root: &Path) -> Vec<[u8; 32]> {
    try_referenced_sha256s(instance_root).unwrap_or_default()
}

/// Returns rollback references, including a read error if pruning cannot safely establish them.
pub fn try_referenced_sha256s(instance_root: &Path) -> Result<Vec<[u8; 32]>, RollbackError> {
    Ok(load(instance_root)?
        .into_iter()
        .filter_map(|entry| {
            let mut out = [0u8; 32];
            hex::decode_to_slice(&entry.previous_sha256, &mut out).ok()?;
            Some(out)
        })
        .collect())
}

/// A rollback backup that has been written and recorded, while the previous backup it replaces
/// is still on disk. [`PreparedBackup::commit`] retires the previous backup once the rest of the
/// update has succeeded; [`PreparedBackup::abort`] restores the previous manifest instead.
#[derive(Debug)]
#[must_use = "a prepared backup must be committed or aborted"]
pub struct PreparedBackup {
    entry: RollbackEntry,
    previous_manifest: Option<RollbackManifest>,
    retired: Option<RollbackEntry>,
    backup_created: bool,
}

impl PreparedBackup {
    pub fn entry(&self) -> &RollbackEntry {
        &self.entry
    }

    /// Deletes the backup JAR of the rollback entry this backup replaced.
    pub fn commit(self, instance_root: &Path) -> RollbackEntry {
        let _guard = ROLLBACK_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(retired) = &self.retired
            && retired.backup_file_name != self.entry.backup_file_name
        {
            remove_retired_backup(instance_root, retired);
        }
        self.entry
    }

    /// Restores the rollback manifest as it was before [`prepare_backup`] and removes the backup
    /// JAR it created, keeping the previous rollback backup usable.
    pub fn abort(self, instance_root: &Path) -> Result<(), RollbackError> {
        let _guard = ROLLBACK_LOCK.lock().map_err(io_error)?;
        match &self.previous_manifest {
            Some(manifest) => save_manifest(instance_root, manifest)?,
            None => match fs::remove_file(manifest_path(instance_root)) {
                Ok(()) => {},
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(io_error(error)),
            },
        }
        let still_referenced = self
            .previous_manifest
            .iter()
            .flat_map(|manifest| &manifest.entries)
            .any(|entry| entry.backup_file_name == self.entry.backup_file_name);
        if self.backup_created && !still_referenced {
            remove_retired_backup(instance_root, &self.entry);
        }
        if self.previous_manifest.is_none() {
            let _ = fs::remove_dir(rollback_dir(instance_root));
        }
        Ok(())
    }
}

/// Saves a verified copy of `existing_jar` in `<instance_root>/.aurora-rollback/` before an update replaces it.
pub fn save_backup(
    instance_root: &Path,
    existing_jar: &Path,
    params: SaveRollbackParams,
) -> Result<RollbackEntry, RollbackError> {
    Ok(prepare_backup(instance_root, existing_jar, params)?.commit(instance_root))
}

/// Saves a verified copy of `existing_jar` and records it in the manifest, keeping the backup it
/// replaces until the returned [`PreparedBackup`] is committed.
pub fn prepare_backup(
    instance_root: &Path,
    existing_jar: &Path,
    params: SaveRollbackParams,
) -> Result<PreparedBackup, RollbackError> {
    let _guard = ROLLBACK_LOCK.lock().map_err(io_error)?;
    validate_mod_file_name(&params.previous_file_name)?;
    validate_mod_file_name(&params.updated_file_name)?;
    let mods_dir = instance_root.join(".minecraft").join("mods");
    validate_mods_dir(instance_root, &mods_dir)?;
    if existing_jar != mods_dir.join(&params.previous_file_name)
        || !regular_file(existing_jar)?
        || !matches_product(existing_jar, params.product, &params.previous_version)
    {
        return Err(RollbackError(
            "The installed JAR does not match the product and version being updated.".into(),
        ));
    }
    let previous_manifest = load_manifest(instance_root)?;
    let mut manifest = previous_manifest.clone().unwrap_or(RollbackManifest {
        schema_version: ROLLBACK_SCHEMA_VERSION,
        entries: Vec::new(),
        skipped: Vec::new(),
    });
    let product: RollbackProduct = params.product.into();
    manifest.skipped.retain(|(p, _)| *p != product);
    let digest = sha256_file(existing_jar)?;
    let updated = mods_dir.join(&params.updated_file_name);
    let updated_sha256 = if updated != existing_jar && regular_file(&updated)? {
        if !matches_product(&updated, params.product, &params.updated_to_version) {
            return Err(RollbackError("The update path contains a different mod.".into()));
        }
        Some(hex::encode(sha256_file(&updated)?))
    } else {
        None
    };
    let previous_sha256 = hex::encode(digest);
    let backup_file_name = backup_file_name(product, &previous_sha256);
    let dir = rollback_dir(instance_root);
    if !checked_directory(&dir).map_err(io_error)? {
        fs::create_dir(&dir).map_err(io_error)?;
    }
    let backup_path = dir.join(&backup_file_name);
    let backup_exists = regular_file(&backup_path)?;
    let backup_created = !backup_exists;
    if !backup_exists || sha256_file(&backup_path)? != digest {
        copy_and_verify(existing_jar, &backup_path, digest, backup_exists)?;
    }
    let saved_at_unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let entry = RollbackEntry {
        product,
        previous_version: params.previous_version,
        updated_to_version: params.updated_to_version,
        previous_file_name: params.previous_file_name,
        previous_enabled: params.previous_enabled,
        previous_sha256,
        updated_file_name: params.updated_file_name,
        updated_sha256,
        backup_file_name,
        previous_pinned_loader: params.previous_pinned_loader,
        loader_was_changed: params.loader_was_changed,
        saved_at_unix,
    };

    let retired = manifest.entries.iter().find(|entry| entry.product == product).cloned();
    manifest.entries.retain(|existing| existing.product != product);
    manifest.entries.push(entry.clone());
    if let Err(error) = save_manifest(instance_root, &manifest) {
        if backup_created {
            remove_retired_backup(instance_root, &entry);
        }
        return Err(error);
    }

    Ok(PreparedBackup { entry, previous_manifest, retired, backup_created })
}

/// Verifies and restores the saved previous JAR for `product` into `mods_dir`, removing the updated version's JAR(s).
pub fn apply_rollback(
    instance_root: &Path,
    mods_dir: &Path,
    product: Product,
) -> Result<RollbackApplied, RollbackError> {
    let _guard = ROLLBACK_LOCK.lock().map_err(io_error)?;
    validate_mods_dir(instance_root, mods_dir)?;
    let target_product: RollbackProduct = product.into();
    let mut manifest = load_manifest(instance_root)?
        .ok_or_else(|| RollbackError(format!("No rollback backup is available for {}.", product.display_name())))?;
    let Some(entry_index) = manifest.entries.iter().position(|e| e.product == target_product) else {
        return Err(RollbackError(format!("No rollback backup is available for {}.", product.display_name())));
    };
    let entry = &manifest.entries[entry_index];
    let mut expected_sha256 = [0u8; 32];
    hex::decode_to_slice(&entry.previous_sha256, &mut expected_sha256).map_err(io_error)?;
    let backup_path = rollback_dir(instance_root).join(&entry.backup_file_name);
    if sha256_file(&backup_path)? != expected_sha256 {
        return Err(RollbackError("The saved rollback JAR failed SHA-256 verification.".into()));
    }
    if !matches_product(&backup_path, product, &entry.previous_version) {
        return Err(RollbackError(
            "The saved rollback JAR does not match its recorded product and version.".into(),
        ));
    }

    fs::create_dir_all(mods_dir).map_err(io_error)?;
    let restore_path = mods_dir.join(&entry.previous_file_name);
    let updated_name = &entry.updated_file_name;
    let alternate = match updated_name.get(..updated_name.len().saturating_sub(".disabled".len())) {
        Some(base) if updated_name.to_ascii_lowercase().ends_with(".disabled") => base.to_owned(),
        _ => format!("{updated_name}.disabled"),
    };
    let updated_paths = [mods_dir.join(updated_name), mods_dir.join(alternate)];
    let same_path = |left: &Path, right: &Path| {
        if cfg!(windows) {
            left.as_os_str().eq_ignore_ascii_case(right.as_os_str())
        } else {
            left == right
        }
    };
    let mut remove = Vec::new();
    let restore_exists = regular_file(&restore_path)?;
    let already_restored = restore_exists && sha256_file(&restore_path)? == expected_sha256;
    let mut replace = false;
    for path in updated_paths {
        if !regular_file(&path)? {
            continue;
        }
        if same_path(&path, &restore_path) && already_restored {
            continue;
        }
        if !matches_product(&path, product, &entry.updated_to_version) {
            return Err(RollbackError(format!(
                "The recorded update path '{}' contains a different mod.",
                path.display()
            )));
        }
        if let Some(expected) = &entry.updated_sha256
            && hex::encode(sha256_file(&path)?) != *expected
        {
            return Err(RollbackError(format!(
                "The updated JAR at '{}' no longer matches the recorded SHA-256.",
                path.display()
            )));
        }
        if same_path(&path, &restore_path) {
            replace = true;
        } else {
            remove.push(path);
        }
    }
    if restore_exists && !already_restored && !replace {
        return Err(RollbackError(format!("The restore path '{}' is occupied.", restore_path.display())));
    }
    if remove.len() + usize::from(replace) > 1 {
        return Err(RollbackError("Both enabled and disabled copies of the updated JAR are present.".into()));
    }
    if !already_restored {
        copy_and_verify(&backup_path, &restore_path, expected_sha256, replace)?;
    }
    for path in remove {
        fs::remove_file(path).map_err(io_error)?;
    }
    let entry = entry.clone();
    manifest.skipped.retain(|(p, _)| *p != target_product);
    manifest.skipped.push((target_product, entry.updated_to_version.clone()));
    consume_entry(instance_root, manifest, entry_index)?;

    Ok(RollbackApplied {
        product,
        restored_version: entry.previous_version,
        removed_version: entry.updated_to_version,
        restore_pinned_loader: if entry.loader_was_changed {
            Some(entry.previous_pinned_loader)
        } else {
            None
        },
    })
}

/// Removes the stored rollback backup for `product` without modifying the instance's mods.
pub fn discard(instance_root: &Path, product: Product) -> Result<bool, RollbackError> {
    let _guard = ROLLBACK_LOCK.lock().map_err(io_error)?;
    let target_product: RollbackProduct = product.into();
    let Some(manifest) = load_manifest(instance_root)? else {
        return Ok(false);
    };
    let Some(entry_index) = manifest.entries.iter().position(|e| e.product == target_product) else {
        return Ok(false);
    };
    consume_entry(instance_root, manifest, entry_index)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::temp_dir;
    use crate::jar::tests::client_jar;

    #[test]
    fn saves_verifies_rolls_back_and_preserves_user_mods() {
        let root = temp_dir("rollback-ok");
        let mods = root.join(".minecraft").join("mods");
        fs::create_dir_all(&mods).unwrap();

        let old_bytes = client_jar("3.9.0", "1.21.4");
        let new_bytes = client_jar("3.10.0", "1.21.4");
        let old_path = mods.join("aurora-3.9.0.jar");
        let new_path = mods.join("aurora-3.10.0.jar");
        let user_mod = mods.join("some-user-mod.jar");
        fs::write(&old_path, &old_bytes).unwrap();
        fs::write(&new_path, &new_bytes).unwrap();
        fs::write(&user_mod, b"user-mod-bytes").unwrap();

        let entry = save_backup(
            &root,
            &old_path,
            SaveRollbackParams {
                product: Product::Client,
                previous_version: "3.9.0".into(),
                updated_to_version: "3.10.0".into(),
                previous_file_name: "aurora-3.9.0.jar".into(),
                previous_enabled: true,
                updated_file_name: "aurora-3.10.0.jar".into(),
                previous_pinned_loader: Some("0.16.0".into()),
                loader_was_changed: true,
            },
        )
        .unwrap();

        assert_eq!(entry.previous_version, "3.9.0");
        assert_eq!(entry.updated_sha256, Some(hex::encode(Sha256::digest(&new_bytes))));
        assert_eq!(load(&root).unwrap().len(), 1);
        assert_eq!(referenced_sha256s(&root).len(), 1);

        // Simulate the updater retiring the old JAR after saving the backup.
        fs::remove_file(&old_path).unwrap();
        let mismatched_jar =
            crate::jar::tests::jar_bytes(&[("fabric.mod.json", r#"{"id":"aurora","version":"3.10.0"}"#)]);
        fs::write(&new_path, &mismatched_jar).unwrap();
        assert!(apply_rollback(&root, &mods, Product::Client).unwrap_err().to_string().contains("SHA-256"));
        assert_eq!(fs::read(&new_path).unwrap(), mismatched_jar);
        assert!(!old_path.exists());
        fs::write(&new_path, &new_bytes).unwrap();
        fs::write(&old_path, b"other mod using the previous filename").unwrap();
        assert!(apply_rollback(&root, &mods, Product::Client).is_err());
        assert_eq!(fs::read(&old_path).unwrap(), b"other mod using the previous filename");
        assert_eq!(fs::read(&new_path).unwrap(), new_bytes);
        fs::remove_file(&old_path).unwrap();

        let applied = apply_rollback(&root, &mods, Product::Client).unwrap();
        assert_eq!(applied.restored_version, "3.9.0");
        assert_eq!(applied.removed_version, "3.10.0");
        assert_eq!(applied.restore_pinned_loader, Some(Some("0.16.0".into())));
        assert_eq!(fs::read(&old_path).unwrap(), old_bytes);
        assert!(!new_path.exists());
        assert_eq!(fs::read(&user_mod).unwrap(), b"user-mod-bytes");
        assert!(load(&root).unwrap().is_empty());
        assert_eq!(skipped_version(&root, Product::Client).unwrap().as_deref(), Some("3.10.0"));
        assert_eq!(skipped_version(&root, Product::Ephemera).unwrap(), None);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_corrupted_backup_without_touching_current_mod() {
        let root = temp_dir("rollback-corrupt");
        let mods = root.join(".minecraft").join("mods");
        fs::create_dir_all(&mods).unwrap();

        let old_bytes = client_jar("3.9.0", "1.21.4");
        let new_bytes = client_jar("3.10.0", "1.21.4");
        let old_path = mods.join("aurora-3.9.0.jar");
        let new_path = mods.join("aurora-3.10.0.jar");
        fs::write(&old_path, &old_bytes).unwrap();

        let entry = save_backup(
            &root,
            &old_path,
            SaveRollbackParams {
                product: Product::Client,
                previous_version: "3.9.0".into(),
                updated_to_version: "3.10.0".into(),
                previous_file_name: "aurora-3.9.0.jar".into(),
                previous_enabled: true,
                updated_file_name: "aurora-3.10.0.jar".into(),
                previous_pinned_loader: None,
                loader_was_changed: false,
            },
        )
        .unwrap();

        fs::remove_file(&old_path).unwrap();
        fs::write(&new_path, &new_bytes).unwrap();
        fs::write(rollback_dir(&root).join(entry.backup_file_name), b"tampered").unwrap();

        let err = apply_rollback(&root, &mods, Product::Client).unwrap_err();
        assert!(err.to_string().contains("SHA-256"));
        assert!(!old_path.exists());
        assert_eq!(fs::read(&new_path).unwrap(), new_bytes);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discard_clears_backup_and_leaves_mods_untouched() {
        let root = temp_dir("rollback-discard");
        let mods = root.join(".minecraft").join("mods");
        fs::create_dir_all(&mods).unwrap();

        let old_bytes = client_jar("3.9.0", "1.21.4");
        let old_path = mods.join("aurora-3.9.0.jar");
        fs::write(&old_path, &old_bytes).unwrap();

        save_backup(
            &root,
            &old_path,
            SaveRollbackParams {
                product: Product::Client,
                previous_version: "3.9.0".into(),
                updated_to_version: "3.10.0".into(),
                previous_file_name: "aurora-3.9.0.jar".into(),
                previous_enabled: true,
                updated_file_name: "aurora-3.10.0.jar".into(),
                previous_pinned_loader: None,
                loader_was_changed: false,
            },
        )
        .unwrap();

        assert!(discard(&root, Product::Client).unwrap());
        assert!(!discard(&root, Product::Client).unwrap());
        assert!(load(&root).unwrap().is_empty());
        assert!(old_path.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn aborting_a_prepared_update_keeps_the_previous_rollback_backup_and_manifest() {
        let root = temp_dir("rollback-abort");
        let mods = root.join(".minecraft").join("mods");
        fs::create_dir_all(&mods).unwrap();
        let params = |previous: &str, updated: &str| SaveRollbackParams {
            product: Product::Client,
            previous_version: previous.into(),
            updated_to_version: updated.into(),
            previous_file_name: format!("aurora-{previous}.jar"),
            previous_enabled: true,
            updated_file_name: format!("aurora-{updated}.jar"),
            previous_pinned_loader: None,
            loader_was_changed: false,
        };

        // A completed 3.8.0 -> 3.9.0 update left a rollback backup of 3.8.0.
        let first_jar = mods.join("aurora-3.8.0.jar");
        fs::write(&first_jar, client_jar("3.8.0", "1.21.4")).unwrap();
        let first = save_backup(&root, &first_jar, params("3.8.0", "3.9.0")).unwrap();
        fs::remove_file(&first_jar).unwrap();
        let manifest_before = fs::read(manifest_path(&root)).unwrap();
        let first_backup = rollback_dir(&root).join(&first.backup_file_name);
        assert!(first_backup.is_file());

        // A 3.9.0 -> 3.10.0 update prepares its backup, then fails before completing.
        let second_jar = mods.join("aurora-3.9.0.jar");
        fs::write(&second_jar, client_jar("3.9.0", "1.21.4")).unwrap();
        let prepared = prepare_backup(&root, &second_jar, params("3.9.0", "3.10.0")).unwrap();
        let second_backup = rollback_dir(&root).join(&prepared.entry().backup_file_name);
        assert!(first_backup.is_file(), "the previous backup must survive until commit");
        assert!(second_backup.is_file());
        prepared.abort(&root).unwrap();

        assert_eq!(fs::read(manifest_path(&root)).unwrap(), manifest_before);
        assert_eq!(load(&root).unwrap(), vec![first.clone()]);
        assert!(first_backup.is_file());
        assert!(!second_backup.exists());

        // Committing a later successful update retires the old backup.
        let prepared = prepare_backup(&root, &second_jar, params("3.9.0", "3.10.0")).unwrap();
        let entry = prepared.commit(&root);
        assert!(!first_backup.exists());
        assert_eq!(load(&root).unwrap(), vec![entry]);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn aborting_the_first_prepared_backup_leaves_no_rollback_state() {
        let root = temp_dir("rollback-abort-first");
        let mods = root.join(".minecraft").join("mods");
        fs::create_dir_all(&mods).unwrap();
        let jar = mods.join("aurora-3.9.0.jar");
        fs::write(&jar, client_jar("3.9.0", "1.21.4")).unwrap();
        let prepared = prepare_backup(
            &root,
            &jar,
            SaveRollbackParams {
                product: Product::Client,
                previous_version: "3.9.0".into(),
                updated_to_version: "3.10.0".into(),
                previous_file_name: "aurora-3.9.0.jar".into(),
                previous_enabled: true,
                updated_file_name: "aurora-3.10.0.jar".into(),
                previous_pinned_loader: None,
                loader_was_changed: false,
            },
        )
        .unwrap();
        prepared.abort(&root).unwrap();
        assert!(load(&root).unwrap().is_empty());
        assert!(!rollback_dir(&root).exists());
        assert!(jar.is_file());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn saving_a_new_backup_preserves_an_unreadable_manifest_and_its_existing_jar() {
        let root = temp_dir("rollback-invalid-manifest");
        let mods = root.join(".minecraft").join("mods");
        let rollback = rollback_dir(&root);
        fs::create_dir_all(&mods).unwrap();
        fs::create_dir(&rollback).unwrap();
        let old_path = mods.join("aurora-old.jar");
        fs::write(&old_path, client_jar("3.9.0", "1.21.4")).unwrap();
        fs::write(manifest_path(&root), b"invalid JSON").unwrap();
        fs::write(rollback.join("client-prev.jar"), b"previous backup").unwrap();

        assert!(
            save_backup(
                &root,
                &old_path,
                SaveRollbackParams {
                    product: Product::Client,
                    previous_version: "3.9.0".into(),
                    updated_to_version: "3.10.0".into(),
                    previous_file_name: "aurora-old.jar".into(),
                    previous_enabled: true,
                    updated_file_name: "aurora-new.jar".into(),
                    previous_pinned_loader: None,
                    loader_was_changed: false,
                }
            )
            .is_err()
        );
        assert_eq!(fs::read(manifest_path(&root)).unwrap(), b"invalid JSON");
        assert_eq!(fs::read(rollback.join("client-prev.jar")).unwrap(), b"previous backup");
        assert_eq!(fs::read_dir(&rollback).unwrap().count(), 2);
        fs::remove_dir_all(&root).unwrap();
    }
}
