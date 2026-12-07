//! Conflict detection for Ephemera (renderer replacements) and Aurora Client (`breaks` declarations).
//!
//! All checks here are pure and read-only: scanning `mods/` reads Fabric metadata from regular files without
//! mutating anything.

use std::path::Path;

use crate::{
    Product,
    jar::{self, Dependency, InstalledModInfo, ModInfo},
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
        if !meta.is_file() || meta.file_type().is_symlink() {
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
        if let Some(info) = jar::inspect_installed(&path) {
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

/// Returns the version of an enabled `fabric-api` (or `fabric`) mod in `installed`, if present.
pub fn installed_fabric_api_version(installed: &[InstalledModEntry]) -> Option<&str> {
    installed
        .iter()
        .filter(|entry| entry.enabled && !is_server_only(&entry.info))
        .find_map(|entry| entry.info.provides_mod("fabric-api").or_else(|| entry.info.provides_mod("fabric")))
}

/// Returns all enabled renderer mods (`sodium`, `iris`, `vulkanmod`, `nvidium`) in `installed`.
pub fn conflicting_renderer_mods(installed: &[InstalledModEntry]) -> Vec<ModConflict> {
    let mut conflicts = Vec::new();
    for entry in installed.iter().filter(|entry| entry.enabled && !is_server_only(&entry.info)) {
        if let Some(renderer_id) = entry.info.all_mod_ids().find(|id| is_ephemera_conflicting_renderer(id)) {
            let display_name = entry.info.display_name().to_owned();
            conflicts.push(ModConflict {
                kind: ConflictKind::RendererConflict,
                file_name: entry.file_name.clone(),
                mod_id: renderer_id.to_owned(),
                display_name: display_name.clone(),
                reason: format!("{display_name} replaces Minecraft's renderer and conflicts with Ephemera"),
            });
        }
    }
    conflicts
}

/// Finds conflicts that would occur if `ephemera` were installed/enabled alongside `installed`.
pub fn find_ephemera_conflicts(installed: &[InstalledModEntry], ephemera: Option<&ModInfo>) -> Vec<ModConflict> {
    let mut conflicts = conflicting_renderer_mods(installed);
    for entry in installed.iter().filter(|entry| entry.enabled && !is_server_only(&entry.info)) {
        if entry.info.id == Product::Ephemera.mod_id() {
            push_unique(
                &mut conflicts,
                ModConflict {
                    kind: ConflictKind::DuplicateMod,
                    file_name: entry.file_name.clone(),
                    mod_id: entry.info.id.clone(),
                    display_name: entry.info.display_name().to_owned(),
                    reason: format!("Another copy of Ephemera ({}) is already enabled", entry.file_name),
                },
            );
            continue;
        }
        if let Some(ephemera) = ephemera {
            collect_declared_breaks(&mut conflicts, Product::Ephemera, ephemera, entry);
        }
    }
    conflicts
}

/// Finds conflicts that would occur if `client` were installed/enabled alongside `installed`.
pub fn find_client_conflicts(installed: &[InstalledModEntry], client: &ModInfo) -> Vec<ModConflict> {
    let mut conflicts = Vec::new();
    for entry in installed.iter().filter(|entry| entry.enabled && !is_server_only(&entry.info)) {
        if entry.info.id == Product::Client.mod_id() {
            push_unique(
                &mut conflicts,
                ModConflict {
                    kind: ConflictKind::DuplicateMod,
                    file_name: entry.file_name.clone(),
                    mod_id: entry.info.id.clone(),
                    display_name: entry.info.display_name().to_owned(),
                    reason: format!("Another copy of Aurora Client ({}) is already enabled", entry.file_name),
                },
            );
            continue;
        }
        collect_declared_breaks(&mut conflicts, Product::Client, client, entry);
    }
    conflicts
}

/// Finds active Ephemera renderer conflicts and declared `breaks` conflicts already present in `installed`.
///
/// Only enabled mods are considered. Returns `(ephemera_conflicts, client_breaks)` where:
/// - `ephemera_conflicts` is non-empty only when an enabled `ephemera` mod is present alongside conflicting mods.
/// - `client_breaks` is non-empty only when an enabled `aurora` mod is present alongside a mod in its `breaks` list
///   (or a mod that declares `breaks` on `aurora`).
pub fn find_active_conflicts(installed: &[InstalledModEntry]) -> (Vec<ModConflict>, Vec<ModConflict>) {
    let mut ephemera_conflicts = Vec::new();
    let mut client_breaks = Vec::new();

    let enabled_ephemera: Vec<_> = installed
        .iter()
        .filter(|entry| entry.enabled && entry.info.id == Product::Ephemera.mod_id())
        .collect();
    if !enabled_ephemera.is_empty() {
        for conflict in conflicting_renderer_mods(installed) {
            push_unique(&mut ephemera_conflicts, conflict);
        }
        for ephemera in &enabled_ephemera {
            for entry in installed
                .iter()
                .filter(|entry| entry.enabled && !is_server_only(&entry.info) && entry.file_name != ephemera.file_name)
            {
                collect_installed_breaks(&mut ephemera_conflicts, Product::Ephemera, &ephemera.info, entry);
            }
        }
    }

    let enabled_clients: Vec<_> = installed
        .iter()
        .filter(|entry| entry.enabled && entry.info.id == Product::Client.mod_id())
        .collect();
    for client in &enabled_clients {
        for entry in installed
            .iter()
            .filter(|entry| entry.enabled && !is_server_only(&entry.info) && entry.file_name != client.file_name)
        {
            collect_installed_breaks(&mut client_breaks, Product::Client, &client.info, entry);
        }
    }

    (ephemera_conflicts, client_breaks)
}

fn collect_declared_breaks(
    conflicts: &mut Vec<ModConflict>,
    product: Product,
    candidate: &ModInfo,
    entry: &InstalledModEntry,
) {
    let product_name = product.display_name();
    check_breaks_list(
        conflicts,
        product_name,
        &candidate.breaks,
        entry,
        |dep| entry.info.provides_mod(&dep.mod_id),
        |dep| format!("{product_name} breaks {} ({})", entry.info.display_name(), dep.requirement),
    );
    check_reverse_breaks(conflicts, product, &candidate.version, entry);
}

fn collect_installed_breaks(
    conflicts: &mut Vec<ModConflict>,
    product: Product,
    installed_product: &InstalledModInfo,
    entry: &InstalledModEntry,
) {
    let product_name = product.display_name();
    check_breaks_list(
        conflicts,
        product_name,
        &installed_product.breaks,
        entry,
        |dep| entry.info.provides_mod(&dep.mod_id),
        |dep| format!("{product_name} breaks {} ({})", entry.info.display_name(), dep.requirement),
    );
    check_reverse_breaks(conflicts, product, &installed_product.version, entry);
}

fn check_breaks_list<'a>(
    conflicts: &mut Vec<ModConflict>,
    _product_name: &str,
    breaks: &'a [Dependency],
    entry: &InstalledModEntry,
    version_of: impl Fn(&Dependency) -> Option<&'a str>,
    reason_for: impl Fn(&Dependency) -> String,
) {
    for dep in breaks {
        if is_builtin(&dep.mod_id) {
            continue;
        }
        if let Some(version) = version_of(dep)
            && versions::satisfies(version, &dep.requirement) != Ok(false)
        {
            push_unique(
                conflicts,
                ModConflict {
                    kind: ConflictKind::DeclaredBreak,
                    file_name: entry.file_name.clone(),
                    mod_id: dep.mod_id.clone(),
                    display_name: entry.info.display_name().to_owned(),
                    reason: reason_for(dep),
                },
            );
        }
    }
}

fn check_reverse_breaks(
    conflicts: &mut Vec<ModConflict>,
    product: Product,
    product_version: &str,
    entry: &InstalledModEntry,
) {
    for dep in &entry.info.breaks {
        if dep.mod_id == product.mod_id() && versions::satisfies(product_version, &dep.requirement) != Ok(false) {
            push_unique(
                conflicts,
                ModConflict {
                    kind: ConflictKind::DeclaredBreak,
                    file_name: entry.file_name.clone(),
                    mod_id: entry.info.id.clone(),
                    display_name: entry.info.display_name().to_owned(),
                    reason: format!(
                        "{} breaks {} ({})",
                        entry.info.display_name(),
                        product.display_name(),
                        dep.requirement
                    ),
                },
            );
        }
    }
}

fn is_builtin(mod_id: &str) -> bool {
    matches!(mod_id, "minecraft" | "fabricloader" | "java")
}

fn is_server_only(info: &InstalledModInfo) -> bool {
    info.environment.as_deref() == Some("server")
}

fn push_unique(conflicts: &mut Vec<ModConflict>, conflict: ModConflict) {
    if !conflicts
        .iter()
        .any(|existing| existing.file_name == conflict.file_name && existing.kind == conflict.kind)
    {
        conflicts.push(conflict);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jar::{NestedModInfo, tests::jar_bytes};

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

    fn client_info(breaks: &[(&str, &str)]) -> ModInfo {
        ModInfo {
            id: "aurora".into(),
            version: "3.10.0".into(),
            environment: Some("client".into()),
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
