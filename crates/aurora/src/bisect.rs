//! Binary-search ("Mod Bisect") crash troubleshooter.
//!
//! Persists a schema-1 session file (`<instance_root>/.mod-bisect.json`) tracking the original enabled state of
//! every toggleable user mod, splitting suspects in half across test launches. Protected core mods (`aurora`,
//! `fabric-api`, `fabric`) are never disabled.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::jar;

pub const BISECT_SCHEMA_VERSION: u32 = 1;

/// Fabric mod IDs that Mod Bisect never disables so the instance stays bootable while testing user mods.
const PROTECTED_MOD_IDS: &[&str] = &["aurora", "fabric-api", "fabric"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BisectStatus {
    InProgress,
    FoundCulprit,
    NoCulpritFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BisectStepSnapshot {
    suspects: Vec<String>,
    known_good: Vec<String>,
    active_test_group: Vec<String>,
    step: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BisectSession {
    pub schema_version: u32,
    pub status: BisectStatus,
    /// Original `enabled` state of every toggleable mod when bisect started (keyed by base filename without `.disabled`).
    pub original_enabled: BTreeMap<String, bool>,
    /// Human-friendly display names keyed by base filename.
    pub display_names: BTreeMap<String, String>,
    /// Candidate mods that may contain the crashing mod.
    pub suspects: Vec<String>,
    /// Mods proven not to cause the crash on their own.
    pub known_good: Vec<String>,
    /// The half currently enabled for this test launch.
    pub active_test_group: Vec<String>,
    pub step: u32,
    pub estimated_total_steps: u32,
    #[serde(default)]
    pub culprit: Option<String>,
    #[serde(default)]
    history: Vec<BisectStepSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BisectView {
    pub status: BisectStatus,
    pub step: u32,
    pub estimated_total_steps: u32,
    pub remaining_suspects: usize,
    pub active_test_count: usize,
    pub can_undo: bool,
    pub culprit_file: Option<String>,
    pub culprit_name: Option<String>,
    pub active_test_names: Vec<String>,
}

impl BisectSession {
    pub fn to_view(&self) -> BisectView {
        let culprit_name = self
            .culprit
            .as_ref()
            .map(|id| self.display_names.get(id).cloned().unwrap_or_else(|| id.clone()));
        let active_test_names = self
            .active_test_group
            .iter()
            .take(12)
            .map(|id| self.display_names.get(id).cloned().unwrap_or_else(|| id.clone()))
            .collect();
        BisectView {
            status: self.status,
            step: self.step,
            estimated_total_steps: self.estimated_total_steps,
            remaining_suspects: self.suspects.len(),
            active_test_count: self.active_test_group.len(),
            can_undo: !self.history.is_empty(),
            culprit_file: self.culprit.clone(),
            culprit_name,
            active_test_names,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BisectError(pub String);

fn session_path(instance_root: &Path) -> PathBuf {
    instance_root.join(".mod-bisect.json")
}

pub fn load(instance_root: &Path) -> Result<Option<BisectSession>, BisectError> {
    let path = session_path(instance_root);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(BisectError(format!("Could not read bisect session: {e}"))),
    };
    let session: BisectSession =
        serde_json::from_str(&text).map_err(|e| BisectError(format!("The bisect session file is malformed: {e}")))?;
    if session.schema_version != BISECT_SCHEMA_VERSION {
        return Err(BisectError(format!("Unsupported bisect session schema {}.", session.schema_version)));
    }
    Ok(Some(session))
}

fn save(instance_root: &Path, session: &BisectSession) -> Result<(), BisectError> {
    let path = session_path(instance_root);
    let tmp = instance_root.join(format!(".mod-bisect.json.tmp-{}", std::process::id()));
    let json = serde_json::to_string_pretty(session).map_err(|e| BisectError(e.to_string()))?;
    fs::write(&tmp, format!("{json}\n")).map_err(|e| BisectError(e.to_string()))?;
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        BisectError(e.to_string())
    })
}

fn delete_session_file(instance_root: &Path) -> Result<(), BisectError> {
    let path = session_path(instance_root);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(BisectError(e.to_string())),
    }
}

fn ceil_log2(n: usize) -> u32 {
    if n <= 1 {
        0
    } else {
        usize::BITS - (n - 1).leading_zeros()
    }
}

fn strip_disabled_suffix(file_name: &str) -> Option<&str> {
    const SUFFIX: &str = ".disabled";
    if file_name.len() > SUFFIX.len() && file_name[file_name.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX) {
        Some(&file_name[..file_name.len() - SUFFIX.len()])
    } else {
        None
    }
}

struct ScannedBisectMod {
    base_name: String,
    current_name: String,
    display_name: String,
    enabled: bool,
    protected: bool,
}

fn scan_toggleable_mods(mods_dir: &Path) -> Vec<ScannedBisectMod> {
    let Ok(entries) = fs::read_dir(mods_dir) else {
        return Vec::new();
    };
    let mut mods = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                continue;
            }
        }
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = file_name.to_ascii_lowercase();
        let (base_name, enabled) = if lower.ends_with(".jar") {
            (file_name.to_owned(), true)
        } else if lower.ends_with(".jar.disabled") {
            let Some(base) = strip_disabled_suffix(file_name) else {
                continue;
            };
            (base.to_owned(), false)
        } else {
            continue;
        };

        let fabric_info = jar::inspect_installed(&path);
        let protected = fabric_info.as_ref().is_some_and(|info| PROTECTED_MOD_IDS.iter().any(|&id| info.id == id));
        let display_name = fabric_info
            .as_ref()
            .map(|info| info.display_name().to_owned())
            .unwrap_or_else(|| base_name.trim_end_matches(".jar").to_owned());

        mods.push(ScannedBisectMod {
            base_name,
            current_name: file_name.to_owned(),
            display_name,
            enabled,
            protected,
        });
    }
    mods.sort_by(|a, b| a.base_name.cmp(&b.base_name));
    mods
}

fn rename_mod(mods_dir: &Path, current_name: &str, target_name: &str) -> Result<(), BisectError> {
    for name in [current_name, target_name] {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") || name.contains(':') {
            return Err(BisectError(format!("Refused to modify unsafe mod path '{name}'")));
        }
    }
    let source = mods_dir.join(current_name);
    let target = mods_dir.join(target_name);
    if source.parent() != Some(mods_dir) || target.parent() != Some(mods_dir) {
        return Err(BisectError("Refused to modify path outside mods folder".into()));
    }
    if fs::symlink_metadata(&target).is_ok() {
        return Err(BisectError(format!(
            "Cannot rename '{current_name}' because '{target_name}' already exists"
        )));
    }
    fs::rename(&source, &target).map_err(|e| BisectError(format!("Could not toggle '{current_name}': {e}")))
}

fn apply_mod_states(mods_dir: &Path, desired: &BTreeMap<String, bool>) -> Result<(), BisectError> {
    for entry in scan_toggleable_mods(mods_dir) {
        if entry.protected {
            continue;
        }
        let Some(&want) = desired.get(&entry.base_name) else {
            continue;
        };
        if entry.enabled != want {
            let target_name = if want {
                entry.base_name.clone()
            } else {
                format!("{}.disabled", entry.base_name)
            };
            rename_mod(mods_dir, &entry.current_name, &target_name)?;
        }
    }
    Ok(())
}

fn apply_test_group(mods_dir: &Path, session: &BisectSession) -> Result<(), BisectError> {
    let mut desired = BTreeMap::new();
    for mod_file in session.original_enabled.keys() {
        let enabled = session.active_test_group.contains(mod_file) || session.known_good.contains(mod_file);
        desired.insert(mod_file.clone(), enabled);
    }
    apply_mod_states(mods_dir, &desired)
}

pub fn start(instance_root: &Path, mods_dir: &Path) -> Result<BisectSession, BisectError> {
    if load(instance_root)?.is_some() {
        return Err(BisectError("A Mod Bisect session is already active for this instance.".into()));
    }
    let mut original_enabled = BTreeMap::new();
    let mut display_names = BTreeMap::new();
    let mut suspects = Vec::new();
    for entry in scan_toggleable_mods(mods_dir) {
        if entry.protected {
            continue;
        }
        original_enabled.insert(entry.base_name.clone(), entry.enabled);
        display_names.insert(entry.base_name.clone(), entry.display_name);
        if entry.enabled {
            suspects.push(entry.base_name);
        }
    }
    if suspects.len() < 2 {
        return Err(BisectError(
            "Mod Bisect needs at least 2 enabled user mods (Aurora Client and Fabric API stay enabled).".into(),
        ));
    }
    let mid = suspects.len() / 2;
    let active_test_group = suspects[..mid].to_vec();
    let estimated_total_steps = ceil_log2(suspects.len()).max(1);
    let session = BisectSession {
        schema_version: BISECT_SCHEMA_VERSION,
        status: BisectStatus::InProgress,
        original_enabled,
        display_names,
        suspects,
        known_good: Vec::new(),
        active_test_group,
        step: 1,
        estimated_total_steps,
        culprit: None,
        history: Vec::new(),
    };
    apply_test_group(mods_dir, &session)?;
    save(instance_root, &session)?;
    Ok(session)
}

pub fn record_outcome(instance_root: &Path, mods_dir: &Path, crashed: bool) -> Result<BisectSession, BisectError> {
    let mut session =
        load(instance_root)?.ok_or_else(|| BisectError("No Mod Bisect session is active for this instance.".into()))?;
    if session.status != BisectStatus::InProgress {
        return Err(BisectError("This Mod Bisect session has already finished.".into()));
    }
    session.history.push(BisectStepSnapshot {
        suspects: session.suspects.clone(),
        known_good: session.known_good.clone(),
        active_test_group: session.active_test_group.clone(),
        step: session.step,
    });

    let other_half: Vec<String> = session
        .suspects
        .iter()
        .filter(|m| !session.active_test_group.contains(m))
        .cloned()
        .collect();

    if crashed {
        session.suspects = session.active_test_group.clone();
    } else {
        session.known_good.extend(session.active_test_group.clone());
        session.suspects = other_half;
    }

    if session.suspects.len() == 1 {
        session.status = BisectStatus::FoundCulprit;
        session.culprit = Some(session.suspects[0].clone());
        session.active_test_group.clear();
        let mut desired = session.original_enabled.clone();
        if let Some(culprit) = &session.culprit {
            desired.insert(culprit.clone(), false);
        }
        apply_mod_states(mods_dir, &desired)?;
    } else if session.suspects.is_empty() {
        session.status = BisectStatus::NoCulpritFound;
        session.active_test_group.clear();
        apply_mod_states(mods_dir, &session.original_enabled)?;
    } else {
        session.step += 1;
        let mid = session.suspects.len() / 2;
        session.active_test_group = session.suspects[..mid].to_vec();
        apply_test_group(mods_dir, &session)?;
    }

    save(instance_root, &session)?;
    Ok(session)
}

pub fn undo(instance_root: &Path, mods_dir: &Path) -> Result<BisectSession, BisectError> {
    let mut session =
        load(instance_root)?.ok_or_else(|| BisectError("No Mod Bisect session is active for this instance.".into()))?;
    let prev = session
        .history
        .pop()
        .ok_or_else(|| BisectError("There is no previous step to undo.".into()))?;
    session.status = BisectStatus::InProgress;
    session.culprit = None;
    session.suspects = prev.suspects;
    session.known_good = prev.known_good;
    session.active_test_group = prev.active_test_group;
    session.step = prev.step;
    apply_test_group(mods_dir, &session)?;
    save(instance_root, &session)?;
    Ok(session)
}

pub fn finish(instance_root: &Path, mods_dir: &Path, keep_culprit_disabled: bool) -> Result<(), BisectError> {
    let Some(session) = load(instance_root)? else {
        return Ok(());
    };
    let mut desired = session.original_enabled.clone();
    if keep_culprit_disabled && let Some(culprit) = &session.culprit {
        desired.insert(culprit.clone(), false);
    }
    apply_mod_states(mods_dir, &desired)?;
    delete_session_file(instance_root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jar::tests::jar_bytes;

    fn write_mod(dir: &Path, file_name: &str, id: &str, name: &str) {
        let json = format!(r#"{{"schemaVersion":1,"id":"{id}","version":"1.0.0","name":"{name}"}}"#);
        fs::write(dir.join(file_name), jar_bytes(&[("fabric.mod.json", &json)])).unwrap();
    }

    #[test]
    fn binary_search_isolates_culprit_protects_core_mods_and_restores_cleanly() {
        let root = crate::download::tests::temp_dir("bisect-flow");
        let mods_dir = root.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();

        write_mod(&mods_dir, "aurora-3.10.0.jar", "aurora", "Aurora Client");
        write_mod(&mods_dir, "fabric-api-0.166.jar", "fabric-api", "Fabric API");
        write_mod(&mods_dir, "alpha.jar", "alpha", "Alpha");
        write_mod(&mods_dir, "beta.jar", "beta", "Beta");
        write_mod(&mods_dir, "gamma.jar", "gamma", "Gamma");
        write_mod(&mods_dir, "delta.jar", "delta", "Delta");
        write_mod(&mods_dir, "already-off.jar.disabled", "already-off", "Already Off");

        let mut session = start(&root, &mods_dir).unwrap();
        assert_eq!(session.status, BisectStatus::InProgress);
        assert_eq!(session.suspects.len(), 4);
        assert_eq!(session.active_test_group.len(), 2);
        // Aurora Client and Fabric API are never disabled.
        assert!(mods_dir.join("aurora-3.10.0.jar").exists());
        assert!(mods_dir.join("fabric-api-0.166.jar").exists());

        while session.status == BisectStatus::InProgress {
            let crashed = session.active_test_group.iter().any(|m| m == "gamma.jar");
            session = record_outcome(&root, &mods_dir, crashed).unwrap();
            assert!(mods_dir.join("aurora-3.10.0.jar").exists());
            assert!(mods_dir.join("fabric-api-0.166.jar").exists());
        }
        assert_eq!(session.status, BisectStatus::FoundCulprit);
        assert_eq!(session.culprit.as_deref(), Some("gamma.jar"));
        assert!(mods_dir.join("gamma.jar.disabled").exists());
        assert!(mods_dir.join("alpha.jar").exists());

        let undone = undo(&root, &mods_dir).unwrap();
        assert_eq!(undone.status, BisectStatus::InProgress);

        let crashed = undone.active_test_group.iter().any(|m| m == "gamma.jar");
        let found = record_outcome(&root, &mods_dir, crashed).unwrap();
        assert_eq!(found.culprit.as_deref(), Some("gamma.jar"));

        finish(&root, &mods_dir, true).unwrap();
        assert!(load(&root).unwrap().is_none());
        assert!(mods_dir.join("gamma.jar.disabled").exists());
        assert!(mods_dir.join("already-off.jar.disabled").exists());
        assert!(mods_dir.join("alpha.jar").exists());
        assert!(mods_dir.join("beta.jar").exists());
        assert!(mods_dir.join("delta.jar").exists());

        fs::remove_dir_all(&root).unwrap();
    }
}
