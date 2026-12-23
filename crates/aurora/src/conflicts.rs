//! Conflict detection for Ephemera (renderer replacements) and Aurora Client (`breaks` declarations).
//!
//! All checks here are pure and read-only: scanning `mods/` reads Fabric metadata from regular files without
//! mutating anything.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::UNIX_EPOCH,
};

use crate::{
    Product, is_link,
    jar::{self, Dependency, InstalledModInfo, ModInfo, NestedModInfo},
    versions,
};

/// Fabric mod IDs that replace Minecraft's terrain renderer and conflict with Ephemera.
pub const EPHEMERA_CONFLICTING_RENDERERS: &[&str] = &["sodium", "iris", "vulkanmod", "nvidium"];

/// Returns `true` when `mod_id` is a renderer mod known to conflict with Ephemera.
pub fn is_ephemera_conflicting_renderer(mod_id: &str) -> bool {
    EPHEMERA_CONFLICTING_RENDERERS
        .iter()
        .any(|&renderer| renderer.eq_ignore_ascii_case(mod_id))
}

/// One Fabric mod file found inside an instance's `mods/` directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledModEntry {
    pub file_name: String,
    pub enabled: bool,
    pub info: InstalledModInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConflictKind {
    /// A renderer mod (`sodium`, `iris`, `vulkanmod`, `nvidium`) conflicting with Ephemera.
    RendererConflict,
    /// A Fabric `breaks` declaration between an Aurora product and an installed mod.
    DeclaredBreak,
    /// Another enabled JAR already provides the same Aurora product ID.
    DuplicateMod,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModConflict {
    pub kind: ConflictKind,
    pub file_name: String,
    pub mod_id: String,
    pub display_name: String,
    pub reason: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ModStatKey {
    path: PathBuf,
    len: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
}

fn mod_inspect_cache() -> &'static Mutex<HashMap<ModStatKey, Option<InstalledModInfo>>> {
    static CACHE: OnceLock<Mutex<HashMap<ModStatKey, Option<InstalledModInfo>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn inspect_installed_cached(path: &Path, meta: &std::fs::Metadata) -> Option<InstalledModInfo> {
    let key = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| ModStatKey {
            path: path.to_path_buf(),
            len: meta.len(),
            mtime_secs: d.as_secs(),
            mtime_nanos: d.subsec_nanos(),
        });

    if let Some(key) = &key
        && let Ok(cache) = mod_inspect_cache().lock()
        && let Some(cached) = cache.get(key)
    {
        return cached.clone();
    }

    let parsed = jar::inspect_installed(path);
    if let Some(key) = key
        && let Ok(mut cache) = mod_inspect_cache().lock()
    {
        if cache.len() >= 2048 {
            cache.clear();
        }
        cache.insert(key, parsed.clone());
    }
    parsed
}

/// Scans an instance's `mods/` folder for Fabric mod JARs (`.jar` and `.jar.disabled`).
///
/// Only regular files are inspected (never directories or symlinks). Results are sorted by file name.
pub fn scan_mods_dir(mods_dir: &Path) -> Vec<InstalledModEntry> {
    let Ok(entries) = std::fs::read_dir(mods_dir) else {
        return Vec::new();
    };
    let mut mods = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || is_link(&meta) {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let lower = file_name.to_ascii_lowercase();
        let enabled = if lower.ends_with(".jar") {
            true
        } else if lower.ends_with(".jar.disabled") {
            false
        } else {
            continue;
        };
        if let Some(info) = inspect_installed_cached(&path, &meta) {
            mods.push(InstalledModEntry {
                file_name: file_name.to_owned(),
                enabled,
                info,
            });
        }
    }
    mods.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    mods
}

/// Whether an enabled JAR provides `product` to the game.
pub fn is_product_active(installed: &[InstalledModEntry], product: Product) -> bool {
    installed
        .iter()
        .any(|entry| entry.enabled && entry.info.id == product.mod_id() && !is_server_only(&entry.info))
}

struct ActiveMod<'a> {
    entry: &'a InstalledModEntry,
    nested: Vec<&'a NestedModInfo>,
}

fn active_mods(installed: &[InstalledModEntry]) -> Vec<ActiveMod<'_>> {
    let enabled: Vec<_> = installed.iter().filter(|entry| entry.enabled && !is_server_only(&entry.info)).collect();
    let top_level: HashSet<_> = enabled.iter().map(|entry| entry.info.id.as_str()).collect();
    let mut newest = HashMap::<&str, &str>::new();
    for nested in enabled.iter().flat_map(|entry| &entry.info.nested) {
        if top_level.contains(nested.id.as_str()) {
            continue;
        }
        let version = newest.entry(&nested.id).or_insert(&nested.version);
        if versions::compare(&nested.version, version).is_some_and(|order| order.is_gt()) {
            *version = &nested.version;
        }
    }
    enabled
        .into_iter()
        .map(|entry| ActiveMod {
            entry,
            nested: entry
                .info
                .nested
                .iter()
                .filter(|nested| {
                    newest.get(nested.id.as_str()).is_some_and(|version| {
                        *version == nested.version
                            || versions::compare(&nested.version, version).is_some_and(|order| order.is_eq())
                    })
                })
                .collect(),
        })
        .collect()
}

impl<'a> ActiveMod<'a> {
    fn ids(&self) -> impl Iterator<Item = (&'a str, &'a str)> + '_ {
        let info = &self.entry.info;
        std::iter::once(info.id.as_str())
            .chain(info.provides.iter().map(String::as_str))
            .map(|id| (id, info.version.as_str()))
            .chain(self.nested.iter().flat_map(|nested| {
                std::iter::once(nested.id.as_str())
                    .chain(nested.provides.iter().map(String::as_str))
                    .map(|id| (id, nested.version.as_str()))
            }))
    }

    fn breaks(&self) -> impl Iterator<Item = &Dependency> {
        self.entry.info.breaks.iter().chain(self.nested.iter().flat_map(|nested| &nested.breaks))
    }

    fn conflict(&self, kind: ConflictKind, mod_id: &str, reason: String) -> ModConflict {
        ModConflict {
            kind,
            file_name: self.entry.file_name.clone(),
            mod_id: mod_id.to_owned(),
            display_name: self.entry.info.display_name().to_owned(),
            reason,
        }
    }
}

/// Returns the version of an enabled top-level or selected bundled Fabric API provider, if present.
pub fn installed_fabric_api_version(installed: &[InstalledModEntry]) -> Option<&str> {
    active_mods(installed)
        .iter()
        .flat_map(ActiveMod::ids)
        .filter(|(id, _)| matches!(*id, "fabric-api" | "fabric"))
        .map(|(_, version)| version)
        .max_by(|a, b| versions::compare(a, b).unwrap_or(std::cmp::Ordering::Equal))
}

/// Returns enabled renderer mods that conflict with Ephemera.
pub fn conflicting_renderer_mods(installed: &[InstalledModEntry]) -> Vec<ModConflict> {
    renderer_conflicts(&active_mods(installed))
}

fn renderer_conflicts(active: &[ActiveMod<'_>]) -> Vec<ModConflict> {
    active
        .iter()
        .filter_map(|active| {
            let (id, _) = active.ids().find(|(id, _)| is_ephemera_conflicting_renderer(id))?;
            let name = active.entry.info.display_name();
            Some(active.conflict(
                ConflictKind::RendererConflict,
                id,
                format!("{name} replaces Minecraft's renderer and conflicts with Ephemera"),
            ))
        })
        .collect()
}

/// Finds conflicts that would occur if Ephemera were installed or enabled.
pub fn find_ephemera_conflicts(installed: &[InstalledModEntry], ephemera: Option<&ModInfo>) -> Vec<ModConflict> {
    let active = active_mods(installed);
    let mut conflicts = renderer_conflicts(&active);
    collect_product_conflicts(&mut conflicts, &active, Product::Ephemera, ephemera, None);
    conflicts
}

/// Finds conflicts that would occur if Aurora Client were installed or enabled.
pub fn find_client_conflicts(installed: &[InstalledModEntry], client: &ModInfo) -> Vec<ModConflict> {
    let mut conflicts = Vec::new();
    collect_product_conflicts(&mut conflicts, &active_mods(installed), Product::Client, Some(client), None);
    conflicts
}

/// Finds active conflicts for Ephemera and Aurora Client, in that order.
pub fn find_active_conflicts(installed: &[InstalledModEntry]) -> (Vec<ModConflict>, Vec<ModConflict>) {
    let active = active_mods(installed);
    let evaluate = |product: Product| {
        let Some(current) = active.iter().find(|candidate| candidate.entry.info.id == product.mod_id()) else {
            return Vec::new();
        };
        let mut conflicts = if product == Product::Ephemera {
            renderer_conflicts(&active)
        } else {
            Vec::new()
        };
        collect_product_conflicts(&mut conflicts, &active, product, None, Some(current));
        conflicts
    };
    (evaluate(Product::Ephemera), evaluate(Product::Client))
}

fn collect_product_conflicts(
    conflicts: &mut Vec<ModConflict>,
    active: &[ActiveMod<'_>],
    product: Product,
    candidate: Option<&ModInfo>,
    current: Option<&ActiveMod<'_>>,
) {
    for other in active {
        if current.is_some_and(|current| std::ptr::eq(current.entry, other.entry)) {
            continue;
        }
        if other.entry.info.id == product.mod_id() {
            conflicts.push(other.conflict(
                ConflictKind::DuplicateMod,
                product.mod_id(),
                format!(
                    "Another copy of {} ({}) is already enabled",
                    product.display_name(),
                    other.entry.file_name
                ),
            ));
            continue;
        }
        // Actual top-level IDs determine duplicates. Aliases and bundled modules provide versioned IDs.
        let mut outgoing = candidate
            .into_iter()
            .flat_map(|info| &info.breaks)
            .chain(current.into_iter().flat_map(ActiveMod::breaks));
        if let Some(dep) = outgoing
            .find(|dep| !is_builtin(&dep.mod_id) && other.ids().any(|(id, version)| matches_break(dep, id, version)))
        {
            conflicts.push(other.conflict(
                ConflictKind::DeclaredBreak,
                &dep.mod_id,
                format!(
                    "{} breaks {} ({})",
                    product.display_name(),
                    other.entry.info.display_name(),
                    dep.requirement
                ),
            ));
        } else if let Some(dep) = other.breaks().find(|dep| {
            candidate.is_some_and(|info| {
                std::iter::once(info.id.as_str())
                    .chain(info.provides.iter().map(String::as_str))
                    .any(|id| matches_break(dep, id, &info.version))
            }) || current.is_some_and(|current| current.ids().any(|(id, version)| matches_break(dep, id, version)))
        }) {
            conflicts.push(other.conflict(
                ConflictKind::DeclaredBreak,
                &other.entry.info.id,
                format!(
                    "{} breaks {} ({})",
                    other.entry.info.display_name(),
                    product.display_name(),
                    dep.requirement
                ),
            ));
        }
    }
}

fn matches_break(dep: &Dependency, id: &str, version: &str) -> bool {
    dep.mod_id == id && versions::satisfies(version, &dep.requirement) == Ok(true)
}

fn is_builtin(mod_id: &str) -> bool {
    matches!(mod_id, "minecraft" | "fabricloader" | "java")
}

fn is_server_only(info: &InstalledModInfo) -> bool {
    info.environment.as_deref() == Some("server")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jar::tests::jar_bytes;

    fn entry(file_name: &str, enabled: bool, id: &str, version: &str, name: Option<&str>) -> InstalledModEntry {
        InstalledModEntry {
            file_name: file_name.into(),
            enabled,
            info: InstalledModInfo {
                id: id.into(),
                version: version.into(),
                name: name.map(str::to_owned),
                environment: Some("client".into()),
                provides: vec![],
                breaks: vec![],
                nested: vec![],
            },
        }
    }

    #[test]
    fn only_an_enabled_product_is_active() {
        let mods = |enabled, id| vec![entry("a.jar", enabled, id, "1.0.0", None)];
        assert!(is_product_active(&mods(true, "ephemera"), Product::Ephemera));
        assert!(!is_product_active(&mods(false, "ephemera"), Product::Ephemera));
        assert!(!is_product_active(&mods(true, "aurora"), Product::Ephemera));
        assert!(!is_product_active(&[], Product::Ephemera));
    }

    fn client_info(breaks: &[(&str, &str)]) -> ModInfo {
        ModInfo {
            id: "aurora".into(),
            version: "3.10.0".into(),
            environment: Some("client".into()),
            provides: vec![],
            depends: vec![],
            breaks: breaks
                .iter()
                .map(|(mod_id, requirement)| Dependency {
                    mod_id: (*mod_id).into(),
                    requirement: (*requirement).into(),
                })
                .collect(),
            mixin_java_majors: vec![25],
        }
    }

    #[test]
    fn detects_all_four_conflicting_renderers_including_nested_and_provides() {
        let mut nested = entry("pack.jar", true, "pack", "1.0.0", Some("Perf Pack"));
        nested.info.nested.push(NestedModInfo {
            id: "vulkanmod".into(),
            version: "0.5.0".into(),
            provides: vec![],
            breaks: vec![],
        });
        let mut provided = entry("compat.jar", true, "compat", "1.0.0", Some("Compat"));
        provided.info.provides.push("nvidium".into());

        let installed = vec![
            entry("sodium-0.6.jar", true, "sodium", "0.6.0", Some("Sodium")),
            entry("iris-1.8.jar", true, "iris", "1.8.0", Some("Iris")),
            entry("sodium-old.jar.disabled", false, "sodium", "0.5.0", Some("Old Sodium")),
            nested,
            provided,
            entry("fabric-api.jar", true, "fabric-api", "0.166.0", Some("Fabric API")),
        ];

        let conflicts = find_ephemera_conflicts(&installed, None);
        let ids: Vec<&str> = conflicts.iter().map(|c| c.mod_id.as_str()).collect();
        assert_eq!(ids, vec!["sodium", "iris", "vulkanmod", "nvidium"]);
        assert!(conflicts.iter().all(|c| c.kind == ConflictKind::RendererConflict));
    }

    #[test]
    fn checks_client_breaks_and_reverse_breaks_with_version_ranges() {
        let mut reverse = entry("custom-hud.jar", true, "custom-hud", "1.0.0", Some("Custom HUD"));
        reverse.info.breaks.push(Dependency {
            mod_id: "aurora".into(),
            requirement: ">=3.0.0".into(),
        });
        let installed = vec![
            entry("betterhitreg-1.2.jar", true, "betterhitreg", "1.2.0", Some("BetterHitReg")),
            entry("old-mod.jar", true, "oldmod", "1.5.0", Some("OldMod")),
            entry("new-mod.jar", true, "newmod", "3.0.0", Some("NewMod")),
            entry("disabled-break.jar.disabled", false, "betterhitreg", "1.0.0", Some("Disabled")),
            reverse,
        ];
        let client = client_info(&[
            ("betterhitreg", "*"),
            ("oldmod", "<=2.0.0"),
            ("newmod", "<=2.0.0"),
            ("minecraft", "<1.20"),
        ]);

        let conflicts = find_client_conflicts(&installed, &client);
        let files: Vec<&str> = conflicts.iter().map(|c| c.file_name.as_str()).collect();
        assert_eq!(files, vec!["betterhitreg-1.2.jar", "old-mod.jar", "custom-hud.jar"]);
        assert!(conflicts.iter().all(|c| c.kind == ConflictKind::DeclaredBreak));
    }

    #[test]
    fn bundled_alternatives_and_provides_use_the_selected_provider_version() {
        let mut older = entry("old-pack.jar", true, "old-pack", "1.0.0", None);
        older.info.nested.push(NestedModInfo {
            id: "library".into(),
            version: "1.0.0".into(),
            provides: vec!["library-alias".into()],
            breaks: vec![],
        });
        let mut newer = entry("new-pack.jar", true, "new-pack", "1.0.0", None);
        newer.info.nested.push(NestedModInfo {
            id: "library".into(),
            version: "2.0.0".into(),
            provides: vec!["library-alias".into()],
            breaks: vec![Dependency {
                mod_id: "aurora-alias".into(),
                requirement: ">=3".into(),
            }],
        });
        let mut client = client_info(&[("library-alias", "<2")]);
        let mut installed = vec![older, newer];
        assert!(find_client_conflicts(&installed, &client).is_empty());

        client.provides.push("aurora-alias".into());
        let conflicts = find_client_conflicts(&installed, &client);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].file_name, "new-pack.jar");

        installed.push(entry("library.jar", true, "library", "3.0.0", None));
        assert!(find_client_conflicts(&installed, &client).is_empty());
    }

    #[test]
    fn detects_duplicate_aurora_and_ephemera_and_active_conflicts() {
        let mut aurora = entry("aurora-3.10.0.jar", true, "aurora", "3.10.0", Some("Aurora Client"));
        aurora.info.breaks.push(Dependency {
            mod_id: "betterhitreg".into(),
            requirement: "*".into(),
        });
        let installed = vec![
            aurora,
            entry("ephemera-1.6.0.jar", true, "ephemera", "1.6.0", Some("Ephemera")),
            entry("sodium-0.6.jar", true, "sodium", "0.6.0", Some("Sodium")),
            entry("betterhitreg.jar", true, "betterhitreg", "1.0.0", Some("BetterHitReg")),
        ];

        let (ephemera_active, client_active) = find_active_conflicts(&installed);
        assert_eq!(ephemera_active.len(), 1);
        assert_eq!(ephemera_active[0].mod_id, "sodium");
        assert_eq!(client_active.len(), 1);
        assert_eq!(client_active[0].mod_id, "betterhitreg");

        let dup_ephemera = find_ephemera_conflicts(&installed, None);
        assert!(
            dup_ephemera
                .iter()
                .any(|c| c.kind == ConflictKind::DuplicateMod && c.mod_id == "ephemera")
        );

        // When Ephemera is disabled, no active Ephemera conflict is reported.
        let mut disabled_ephemera = installed.clone();
        disabled_ephemera[1].enabled = false;
        let (ephemera_active, client_active) = find_active_conflicts(&disabled_ephemera);
        assert!(ephemera_active.is_empty());
        assert_eq!(client_active.len(), 1);
    }

    #[test]
    fn scans_mods_directory_for_enabled_and_disabled_jars() {
        let dir = crate::download::tests::temp_dir("scan-mods");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("sodium-0.6.jar"),
            jar_bytes(&[("fabric.mod.json", r#"{"id":"sodium","version":"0.6.0","name":"Sodium"}"#)]),
        )
        .unwrap();
        std::fs::write(
            dir.join("iris-1.8.jar.disabled"),
            jar_bytes(&[("fabric.mod.json", r#"{"id":"iris","version":"1.8.0","name":"Iris"}"#)]),
        )
        .unwrap();
        std::fs::write(
            dir.join("fabric-api-0.166.jar"),
            jar_bytes(&[("fabric.mod.json", r#"{"id":"fabric-api","version":"0.166.0"}"#)]),
        )
        .unwrap();
        std::fs::write(dir.join("notes.txt"), b"not a jar").unwrap();

        let scanned = scan_mods_dir(&dir);
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(scanned.len(), 3);
        assert_eq!(installed_fabric_api_version(&scanned), Some("0.166.0"));
        let renderers = conflicting_renderer_mods(&scanned);
        assert_eq!(renderers.len(), 1);
        assert_eq!(renderers[0].mod_id, "sodium");
    }
}
