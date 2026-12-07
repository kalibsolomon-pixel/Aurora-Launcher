//! Binary-search ("Mod Bisect") crash troubleshooter.
//!
//! Persists a schema-1 session file (`<instance_root>/.mod-bisect.json`) tracking the original enabled state of
//! every toggleable user mod, splitting suspects in half across test launches. Protected core mods (`aurora`,
//! `fabric-api`, `fabric`) are never disabled.

use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::{checked_directory, checked_metadata, is_link, jar, mutation_id, safe_component};

static BISECT_LOCK: Mutex<()> = Mutex::new(());
const MAX_SESSION_BYTES: u64 = 4 * 1024 * 1024;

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
    #[serde(default, skip_serializing_if = "is_false")]
    applying: bool,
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

fn is_false(value: &bool) -> bool {
    !value
}

fn io_error(error: impl std::fmt::Display) -> BisectError {
    BisectError(error.to_string())
}

pub fn load(instance_root: &Path) -> Result<Option<BisectSession>, BisectError> {
    let path = session_path(instance_root);
    let Some(meta) = checked_metadata(&path).map_err(io_error)? else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() > MAX_SESSION_BYTES {
        return Err(BisectError("Invalid Mod Bisect session file.".into()));
    }
    let mut text = String::new();
    fs::File::open(&path)
        .map_err(io_error)?
        .take(MAX_SESSION_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(io_error)?;
    let session: BisectSession =
        serde_json::from_str(&text).map_err(|e| BisectError(format!("The bisect session file is malformed: {e}")))?;
    if text.len() as u64 > MAX_SESSION_BYTES || session.schema_version != BISECT_SCHEMA_VERSION {
        return Err(BisectError(format!(
            "Invalid Mod Bisect session or unsupported schema {}.",
            session.schema_version
        )));
    }
    let candidate = |name: &String| session.original_enabled.get(name) == Some(&true);
    let valid_groups = |suspects: &[String], known_good: &[String], active: &[String]| {
        suspects.iter().chain(known_good).all(candidate)
            && active.iter().all(|name| suspects.contains(name))
            && known_good.iter().all(|name| !suspects.contains(name))
    };
    if !session
        .original_enabled
        .keys()
        .all(|name| safe_component(name) && name.to_ascii_lowercase().ends_with(".jar"))
        || !valid_groups(&session.suspects, &session.known_good, &session.active_test_group)
        || !session
            .history
            .iter()
            .all(|step| valid_groups(&step.suspects, &step.known_good, &step.active_test_group))
        || match session.status {
            BisectStatus::InProgress => session.active_test_group.is_empty() || session.culprit.is_some(),
            BisectStatus::FoundCulprit => {
                session.suspects.len() != 1 || session.culprit.as_ref() != session.suspects.first()
            },
            BisectStatus::NoCulpritFound => !session.suspects.is_empty() || session.culprit.is_some(),
        }
    {
        return Err(BisectError("The Mod Bisect session contains invalid mod names or groups.".into()));
    }
    Ok(Some(session))
}

fn save(instance_root: &Path, session: &BisectSession) -> Result<(), BisectError> {
    let path = session_path(instance_root);
    checked_metadata(&path).map_err(io_error)?;
    let tmp = instance_root.join(format!(".mod-bisect.json.{}.tmp", mutation_id()));
    let json = serde_json::to_vec_pretty(session).map_err(io_error)?;
    if json.len() as u64 > MAX_SESSION_BYTES {
        return Err(BisectError("The Mod Bisect session is too large.".into()));
    }
    let file = fs::File::create_new(&tmp).map_err(io_error)?;
    let result = (move || -> Result<(), BisectError> {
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

fn validate_mods_dir(instance_root: &Path, mods_dir: &Path) -> Result<(), BisectError> {
    if mods_dir != instance_root.join(".minecraft").join("mods") {
        return Err(BisectError("The mods folder is outside the instance's managed location.".into()));
    }
    checked_directory(mods_dir).map_err(io_error)?;
    Ok(())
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

struct ScannedBisectMod {
    base_name: String,
    current_name: String,
    display_name: String,
    enabled: bool,
    protected: bool,
}

fn scan_toggleable_mods(mods_dir: &Path) -> Result<Vec<ScannedBisectMod>, BisectError> {
    if !checked_directory(mods_dir).map_err(io_error)? {
        return Ok(Vec::new());
    }
    let mut mods = Vec::new();
    for entry in fs::read_dir(mods_dir).map_err(io_error)? {
        let path = entry.map_err(io_error)?.path();
        let meta = fs::symlink_metadata(&path).map_err(io_error)?;
        if !meta.is_file() || is_link(&meta) {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()).filter(|name| safe_component(name)) else {
            continue;
        };
        let lower = file_name.to_ascii_lowercase();
        let (base_name, enabled) = if lower.ends_with(".jar") {
            (file_name.to_owned(), true)
        } else if lower.ends_with(".jar.disabled") {
            (file_name[..file_name.len() - ".disabled".len()].to_owned(), false)
        } else {
            continue;
        };

        let fabric_info = jar::inspect_installed(&path);
        let protected = PROTECTED_MOD_IDS.iter().any(|id| {
            if let Some(info) = &fabric_info {
                info.provides_mod(id).is_some()
            } else {
                lower.starts_with(&format!("{id}-")) || lower.starts_with(&format!("{id}.jar"))
            }
        });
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
    Ok(mods)
}

fn apply_mod_states(mods_dir: &Path, desired: &BTreeMap<String, bool>) -> Result<(), BisectError> {
    let mut renames = Vec::new();
    for entry in scan_toggleable_mods(mods_dir)? {
        if entry.protected {
            continue;
        }
        let Some(&want) = desired.get(&entry.base_name) else {
            continue;
        };
        if entry.enabled != want {
            let source = mods_dir.join(entry.current_name);
            let target = if want {
                mods_dir.join(entry.base_name)
            } else {
                mods_dir.join(format!("{}.disabled", entry.base_name))
            };
            if checked_metadata(&target).map_err(io_error)?.is_some() {
                return Err(BisectError(format!(
                    "Cannot toggle '{}' because '{}' already exists.",
                    source.display(),
                    target.display()
                )));
            }
            renames.push((source, target));
        }
    }
    for (source, target) in renames {
        fs::rename(&source, &target).map_err(io_error)?;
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

fn apply_session(mods_dir: &Path, session: &BisectSession) -> Result<(), BisectError> {
    if session.status == BisectStatus::InProgress {
        return apply_test_group(mods_dir, session);
    }
    let mut desired = session.original_enabled.clone();
    if let Some(culprit) = &session.culprit {
        desired.insert(culprit.clone(), false);
    }
    apply_mod_states(mods_dir, &desired)
}

fn apply_transition(
    instance_root: &Path,
    mods_dir: &Path,
    mut session: BisectSession,
) -> Result<BisectSession, BisectError> {
    if !session.applying {
        session.applying = true;
        save(instance_root, &session)?;
    }
    apply_session(mods_dir, &session)?;
    session.applying = false;
    save(instance_root, &session)?;
    Ok(session)
}

pub fn start(instance_root: &Path, mods_dir: &Path) -> Result<BisectSession, BisectError> {
    let _guard = BISECT_LOCK.lock().map_err(io_error)?;
    validate_mods_dir(instance_root, mods_dir)?;
    if load(instance_root)?.is_some() {
        return Err(BisectError("A Mod Bisect session is already active for this instance.".into()));
    }
    let mut original_enabled = BTreeMap::new();
    let mut display_names = BTreeMap::new();
    let mut suspects = Vec::new();
    for entry in scan_toggleable_mods(mods_dir)? {
        if entry.protected {
            continue;
        }
        if original_enabled.insert(entry.base_name.clone(), entry.enabled).is_some() {
            return Err(BisectError(format!(
                "Both enabled and disabled copies of '{}' are present.",
                entry.base_name
            )));
        }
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
        applying: false,
    };
    apply_transition(instance_root, mods_dir, session)
}

pub fn record_outcome(instance_root: &Path, mods_dir: &Path, crashed: bool) -> Result<BisectSession, BisectError> {
    let _guard = BISECT_LOCK.lock().map_err(io_error)?;
    validate_mods_dir(instance_root, mods_dir)?;
    let mut session =
        load(instance_root)?.ok_or_else(|| BisectError("No Mod Bisect session is active for this instance.".into()))?;
    if session.applying {
        return apply_transition(instance_root, mods_dir, session);
    }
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
    } else if session.suspects.is_empty() {
        session.status = BisectStatus::NoCulpritFound;
        session.active_test_group.clear();
    } else {
        session.step += 1;
        let mid = session.suspects.len() / 2;
        session.active_test_group = session.suspects[..mid].to_vec();
    }

    apply_transition(instance_root, mods_dir, session)
}

pub fn undo(instance_root: &Path, mods_dir: &Path) -> Result<BisectSession, BisectError> {
    let _guard = BISECT_LOCK.lock().map_err(io_error)?;
    validate_mods_dir(instance_root, mods_dir)?;
    let mut session =
        load(instance_root)?.ok_or_else(|| BisectError("No Mod Bisect session is active for this instance.".into()))?;
    if session.applying {
        return apply_transition(instance_root, mods_dir, session);
    }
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
    apply_transition(instance_root, mods_dir, session)
}

pub fn finish(instance_root: &Path, mods_dir: &Path, keep_culprit_disabled: bool) -> Result<(), BisectError> {
    let _guard = BISECT_LOCK.lock().map_err(io_error)?;
    validate_mods_dir(instance_root, mods_dir)?;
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
        let mods_dir = root.join(".minecraft").join("mods");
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

    #[test]
    fn cancel_restores_an_interrupted_step() {
        let root = crate::download::tests::temp_dir("bisect-interrupted");
        let mods = root.join(".minecraft").join("mods");
        fs::create_dir_all(&mods).unwrap();
        write_mod(&mods, "alpha.jar", "alpha", "Alpha");
        write_mod(&mods, "beta.jar", "beta", "Beta");
        write_mod(&mods, "gamma.jar", "gamma", "Gamma");
        let mut session = start(&root, &mods).unwrap();
        assert!(mods.join("beta.jar.disabled").is_file());

        session.applying = true;
        save(&root, &session).unwrap();
        fs::rename(mods.join("beta.jar.disabled"), mods.join("beta.jar")).unwrap();
        finish(&root, &mods, false).unwrap();
        assert!(mods.join("alpha.jar").is_file());
        assert!(mods.join("beta.jar").is_file());
        assert!(mods.join("gamma.jar").is_file());
        assert!(load(&root).unwrap().is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn duplicate_filename_stems_fail_before_changing_mods() {
        let root = crate::download::tests::temp_dir("bisect-duplicate");
        let mods = root.join(".minecraft").join("mods");
        fs::create_dir_all(&mods).unwrap();
        write_mod(&mods, "alpha.jar", "alpha", "Alpha");
        write_mod(&mods, "beta.jar", "beta", "Beta");
        write_mod(&mods, "beta.jar.disabled", "old-beta", "Old Beta");
        assert!(start(&root, &mods).is_err());
        assert!(load(&root).unwrap().is_none());
        assert!(mods.join("alpha.jar").is_file());
        assert!(mods.join("beta.jar").is_file());
        assert!(mods.join("beta.jar.disabled").is_file());
        fs::remove_dir_all(&root).unwrap();
    }
}
