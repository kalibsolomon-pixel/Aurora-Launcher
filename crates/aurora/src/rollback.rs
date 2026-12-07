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
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Product, jar};

pub const ROLLBACK_SCHEMA_VERSION: u32 = 1;
const ROLLBACK_DIR_NAME: &str = ".aurora-rollback";
const ROLLBACK_MANIFEST_NAME: &str = "rollback.json";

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
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name.starts_with('.')
    {
        return Err(RollbackError(format!("Unsafe mod filename '{name}'.")));
    }
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".jar") && !lower.ends_with(".jar.disabled") {
        return Err(RollbackError(format!("Unexpected mod filename '{name}'.")));
    }
    Ok(())
}

fn validate_backup_file_name(name: &str) -> Result<(), RollbackError> {
    if name != RollbackProduct::Client.backup_file_name() && name != RollbackProduct::Ephemera.backup_file_name() {
        return Err(RollbackError(format!("Unexpected rollback backup filename '{name}'.")));
    }
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<(), RollbackError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(RollbackError(format!("Refusing to access symlink '{}'.", path.display())));
            }
            Ok(())
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(RollbackError(format!("Could not inspect '{}': {err}", path.display()))),
    }
}

fn sha256_file(path: &Path) -> Result<[u8; 32], RollbackError> {
    reject_symlink(path)?;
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

fn copy_and_verify(from: &Path, to: &Path, expected_sha256: [u8; 32]) -> Result<(), RollbackError> {
    reject_symlink(from)?;
    reject_symlink(to)?;
    let parent = to
        .parent()
        .ok_or_else(|| RollbackError(format!("Invalid destination '{}'.", to.display())))?;
    let file_name = to
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| RollbackError(format!("Invalid destination filename '{}'.", to.display())))?;
    let tmp = parent.join(format!(".{file_name}.tmp-{}", std::process::id()));

    let mut src =
        fs::File::open(from).map_err(|err| RollbackError(format!("Could not read '{}': {err}", from.display())))?;
    let mut dst =
        fs::File::create(&tmp).map_err(|err| RollbackError(format!("Could not create '{}': {err}", tmp.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                drop(dst);
                let _ = fs::remove_file(&tmp);
                return Err(RollbackError(format!("Could not read '{}': {err}", from.display())));
            },
        };
        hasher.update(&buf[..n]);
        if let Err(err) = dst.write_all(&buf[..n]) {
            drop(dst);
            let _ = fs::remove_file(&tmp);
            return Err(RollbackError(format!("Could not write '{}': {err}", tmp.display())));
        }
    }
    if let Err(err) = dst.sync_all() {
        drop(dst);
        let _ = fs::remove_file(&tmp);
        return Err(RollbackError(format!("Could not flush '{}': {err}", tmp.display())));
    }
    drop(dst);

    let actual: [u8; 32] = hasher.finalize().into();
    if actual != expected_sha256 {
        let _ = fs::remove_file(&tmp);
        return Err(RollbackError("Copied rollback JAR failed SHA-256 verification.".into()));
    }

    if to.exists() {
        fs::remove_file(to).map_err(|err| {
            let _ = fs::remove_file(&tmp);
            RollbackError(format!("Could not replace '{}': {err}", to.display()))
        })?;
    }
    fs::rename(&tmp, to).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        RollbackError(format!("Could not activate '{}': {err}", to.display()))
    })
}

fn load_manifest(instance_root: &Path) -> Result<Option<RollbackManifest>, RollbackError> {
    let path = manifest_path(instance_root);
    reject_symlink(&path)?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(RollbackError(format!("Could not read rollback manifest: {err}"))),
    };
    let manifest: RollbackManifest =
        serde_json::from_str(&text).map_err(|err| RollbackError(format!("Rollback manifest is malformed: {err}")))?;
    if manifest.schema_version != ROLLBACK_SCHEMA_VERSION {
        return Err(RollbackError(format!(
            "Unsupported rollback manifest schema {}.",
            manifest.schema_version
        )));
    }
    Ok(Some(manifest))
}

fn save_manifest(instance_root: &Path, manifest: &RollbackManifest) -> Result<(), RollbackError> {
    let dir = rollback_dir(instance_root);
    if manifest.entries.is_empty() {
        let path = manifest_path(instance_root);
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        let _ = fs::remove_dir(&dir);
        return Ok(());
    }
    fs::create_dir_all(&dir).map_err(|err| RollbackError(format!("Could not create rollback directory: {err}")))?;
    let path = manifest_path(instance_root);
    let tmp = dir.join(format!(".{ROLLBACK_MANIFEST_NAME}.tmp-{}", std::process::id()));
    let json = serde_json::to_string_pretty(manifest).map_err(|err| RollbackError(err.to_string()))?;
    fs::write(&tmp, format!("{json}\n")).map_err(|err| RollbackError(err.to_string()))?;
    if path.exists() {
        fs::remove_file(&path).map_err(|err| {
            let _ = fs::remove_file(&tmp);
            RollbackError(err.to_string())
        })?;
    }
    fs::rename(&tmp, &path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        RollbackError(err.to_string())
    })
}

/// Loads all recorded rollback entries for an instance. Returns an empty list if none exist.
pub fn load(instance_root: &Path) -> Result<Vec<RollbackEntry>, RollbackError> {
    Ok(load_manifest(instance_root)?.map(|m| m.entries).unwrap_or_default())
}

/// Best-effort SHA-256 list of rollback backups on an instance, used when pruning the shared JAR cache.
pub fn referenced_sha256s(instance_root: &Path) -> Vec<[u8; 32]> {
    let Ok(entries) = load(instance_root) else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|entry| {
            let mut out = [0u8; 32];
            hex::decode_to_slice(&entry.previous_sha256, &mut out).ok()?;
            Some(out)
        })
        .collect()
}

/// Saves a verified copy of `existing_jar` in `<instance_root>/.aurora-rollback/` before an update replaces it.
pub fn save_backup(
    instance_root: &Path,
    existing_jar: &Path,
    params: SaveRollbackParams,
) -> Result<RollbackEntry, RollbackError> {
    validate_mod_file_name(&params.previous_file_name)?;
    validate_mod_file_name(&params.updated_file_name)?;

    let product: RollbackProduct = params.product.into();
    let backup_file_name = product.backup_file_name().to_owned();
    let dir = rollback_dir(instance_root);
    fs::create_dir_all(&dir).map_err(|err| RollbackError(format!("Could not create rollback directory: {err}")))?;
    reject_symlink(&dir)?;

    let digest = sha256_file(existing_jar)?;
    let backup_path = dir.join(&backup_file_name);
    copy_and_verify(existing_jar, &backup_path, digest)?;

    let saved_at_unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);

    let entry = RollbackEntry {
        product,
        previous_version: params.previous_version,
        updated_to_version: params.updated_to_version,
        previous_file_name: params.previous_file_name,
        previous_enabled: params.previous_enabled,
        previous_sha256: hex::encode(digest),
        updated_file_name: params.updated_file_name,
        backup_file_name,
        previous_pinned_loader: params.previous_pinned_loader,
        loader_was_changed: params.loader_was_changed,
        saved_at_unix,
    };

    let mut manifest = load_manifest(instance_root)?.unwrap_or(RollbackManifest {
        schema_version: ROLLBACK_SCHEMA_VERSION,
        entries: Vec::new(),
    });
    manifest.entries.retain(|existing| existing.product != product);
    manifest.entries.push(entry.clone());
    save_manifest(instance_root, &manifest)?;

    Ok(entry)
}

/// Verifies and restores the saved previous JAR for `product` into `mods_dir`, removing the updated version's JAR(s).
pub fn apply_rollback(
    instance_root: &Path,
    mods_dir: &Path,
    product: Product,
) -> Result<RollbackApplied, RollbackError> {
    let target_product: RollbackProduct = product.into();
    let mut manifest = load_manifest(instance_root)?
        .ok_or_else(|| RollbackError(format!("No rollback backup is available for {}.", product.display_name())))?;
    let Some(entry_index) = manifest.entries.iter().position(|e| e.product == target_product) else {
        return Err(RollbackError(format!("No rollback backup is available for {}.", product.display_name())));
    };
    let entry = manifest.entries[entry_index].clone();

    validate_mod_file_name(&entry.previous_file_name)?;
    validate_mod_file_name(&entry.updated_file_name)?;
    validate_backup_file_name(&entry.backup_file_name)?;

    let mut expected_sha256 = [0u8; 32];
    hex::decode_to_slice(&entry.previous_sha256, &mut expected_sha256)
        .map_err(|_| RollbackError("Rollback manifest contains an invalid SHA-256 digest.".into()))?;

    let backup_path = rollback_dir(instance_root).join(&entry.backup_file_name);
    if !backup_path.is_file() {
        return Err(RollbackError(format!(
            "The rollback backup for {} {} is missing.",
            product.display_name(),
            entry.previous_version
        )));
    }
    let actual_backup_sha = sha256_file(&backup_path)?;
    if actual_backup_sha != expected_sha256 {
        return Err(RollbackError(format!(
            "The rollback backup for {} {} failed SHA-256 verification and cannot be restored.",
            product.display_name(),
            entry.previous_version
        )));
    }

    fs::create_dir_all(mods_dir).map_err(|err| RollbackError(format!("Could not prepare mods folder: {err}")))?;
    let restore_path = mods_dir.join(&entry.previous_file_name);
    copy_and_verify(&backup_path, &restore_path, expected_sha256)?;

    // Remove the updated product's JAR(s) without touching the restored file or any user mods.
    if let Ok(read_dir) = fs::read_dir(mods_dir) {
        for dir_entry in read_dir.flatten() {
            let file_name = dir_entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            if name_str == entry.previous_file_name {
                continue;
            }
            let path = dir_entry.path();
            if fs::symlink_metadata(&path).map_or(true, |m| !m.file_type().is_file()) {
                continue;
            }
            let is_updated_name = name_str == entry.updated_file_name
                || name_str == format!("{}.disabled", entry.updated_file_name)
                || entry.updated_file_name == format!("{name_str}.disabled");
            let is_same_product = jar::inspect_installed(&path).is_some_and(|info| info.id == product.mod_id());
            if is_updated_name || is_same_product {
                let _ = fs::remove_file(&path);
            }
        }
    }

    manifest.entries.remove(entry_index);
    let _ = fs::remove_file(&backup_path);
    save_manifest(instance_root, &manifest)?;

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
    let target_product: RollbackProduct = product.into();
    let Some(mut manifest) = load_manifest(instance_root)? else {
        return Ok(false);
    };
    let Some(entry_index) = manifest.entries.iter().position(|e| e.product == target_product) else {
        return Ok(false);
    };
    let entry = manifest.entries.remove(entry_index);
    if validate_backup_file_name(&entry.backup_file_name).is_ok() {
        let _ = fs::remove_file(rollback_dir(instance_root).join(&entry.backup_file_name));
    }
    save_manifest(instance_root, &manifest)?;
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
        let mods = root.join("mods");
        fs::create_dir_all(&mods).unwrap();

        let old_bytes = client_jar("3.9.0", "1.21.4");
        let new_bytes = client_jar("3.10.0", "1.21.4");
        let old_path = mods.join("aurora-3.9.0.jar");
        let new_path = mods.join("aurora-3.10.0.jar");
        let user_mod = mods.join("some-user-mod.jar");
        fs::write(&old_path, &old_bytes).unwrap();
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
        assert_eq!(load(&root).unwrap().len(), 1);
        assert_eq!(referenced_sha256s(&root).len(), 1);

        // Simulate update swapping the JAR in mods/.
        fs::remove_file(&old_path).unwrap();
        fs::write(&new_path, &new_bytes).unwrap();

        let applied = apply_rollback(&root, &mods, Product::Client).unwrap();
        assert_eq!(applied.restored_version, "3.9.0");
        assert_eq!(applied.removed_version, "3.10.0");
        assert_eq!(applied.restore_pinned_loader, Some(Some("0.16.0".into())));
        assert_eq!(fs::read(&old_path).unwrap(), old_bytes);
        assert!(!new_path.exists());
        assert_eq!(fs::read(&user_mod).unwrap(), b"user-mod-bytes");
        assert!(load(&root).unwrap().is_empty());
        assert!(!rollback_dir(&root).exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_corrupted_backup_without_touching_current_mod() {
        let root = temp_dir("rollback-corrupt");
        let mods = root.join("mods");
        fs::create_dir_all(&mods).unwrap();

        let old_bytes = client_jar("3.9.0", "1.21.4");
        let new_bytes = client_jar("3.10.0", "1.21.4");
        let old_path = mods.join("aurora-3.9.0.jar");
        let new_path = mods.join("aurora-3.10.0.jar");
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

        fs::remove_file(&old_path).unwrap();
        fs::write(&new_path, &new_bytes).unwrap();
        fs::write(rollback_dir(&root).join("client-prev.jar"), b"tampered").unwrap();

        let err = apply_rollback(&root, &mods, Product::Client).unwrap_err();
        assert!(err.to_string().contains("SHA-256"));
        assert!(!old_path.exists());
        assert_eq!(fs::read(&new_path).unwrap(), new_bytes);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discard_clears_backup_and_leaves_mods_untouched() {
        let root = temp_dir("rollback-discard");
        let mods = root.join("mods");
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
}
