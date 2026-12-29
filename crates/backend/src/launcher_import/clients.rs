//! Lunar and legacy Feather store mods per game version. Dawn and OneClient have local game directories.
//! Never follow launcher-supplied paths into a shared game directory.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use bridge::{
    import::{ImportFromOtherLauncherJob, OtherLauncher},
    modal_action::{ModalAction, ProgressTrackerFinishType},
};
use schema::{instance::InstanceConfiguration, loader::Loader};
use serde::Deserialize;

use crate::storage::{is_reparse_or_symlink, plain_directory};

struct Profile {
    name: String,
    configuration: InstanceConfiguration,
    contents: Contents,
}

enum Contents {
    Mods,
    Game,
}

fn plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !is_reparse_or_symlink(&meta))
}

fn folders(path: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let entries = if plain_directory(path) {
        fs::read_dir(path).ok()
    } else {
        None
    };
    entries
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| !entry.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|entry| entry.path())
        .filter(|path| plain_directory(path))
}

fn mod_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    !name.starts_with('.') && (name.ends_with(".jar") || name.ends_with(".jar.disabled")) && plain_file(path)
}

fn valid_version(version: &str) -> bool {
    (1..=64).contains(&version.len())
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version.bytes().all(|c| c.is_ascii_alphanumeric() || b".-+_".contains(&c))
        && !version.ends_with('.')
}

fn mod_profile(launcher: OtherLauncher, path: &Path) -> Option<Profile> {
    let folder = path.file_name()?.to_str()?;
    let (version, loader) = match launcher {
        OtherLauncher::Lunar => {
            let (loader, version) = folder.split_once('-')?;
            (version, Loader::from_name(loader)?)
        },
        OtherLauncher::Dawn => {
            let (version, suffix) = folder.split_once('-').unwrap_or((folder, ""));
            let loader = match suffix {
                "fabric" | "feather-fabric" | "dawn-fabric" => Loader::Fabric,
                "forge" | "feather-forge" | "dawn-forge" => Loader::Forge,
                "" | "feather" | "dawn" if matches!(version, "1.8.9" | "1.12.2") => Loader::Forge,
                _ => return None,
            };
            (version, loader)
        },
        _ => return None,
    };
    if loader == Loader::Vanilla
        || !valid_version(version)
        || !fs::read_dir(path).ok()?.flatten().any(|entry| mod_file(&entry.path()))
    {
        return None;
    }
    let client = if matches!(launcher, OtherLauncher::Dawn) {
        "Feather Client"
    } else {
        launcher.name()
    };
    let mut name = format!("{client} {version} {}", loader.pretty_name());
    if matches!(launcher, OtherLauncher::Lunar) {
        let profile = path.parent()?.parent()?.file_name()?.to_str()?;
        if profile != version && !version.starts_with(&format!("{profile}.")) {
            name.push_str(&format!(" ({profile})"));
        }
    }
    Some(Profile {
        name,
        configuration: InstanceConfiguration::new(version.into(), loader),
        contents: Contents::Mods,
    })
}

#[derive(Deserialize)]
struct Cluster {
    name: String,
    mc_version: String,
    mc_loader: String,
    mc_loader_version: Option<String>,
    user_created: Option<bool>,
}

const GAME_FILES: &[&str] = &["options.txt", "optionsof.txt", "servers.dat"];
const GAME_FOLDERS: &[&str] = &[
    "config",
    "resourcepacks",
    "shaderpacks",
    "screenshots",
    "datapacks",
    "saves",
    "worlds",
];

fn has_local_content(path: &Path) -> bool {
    GAME_FILES.iter().any(|name| plain_file(&path.join(name)))
        || GAME_FOLDERS.iter().copied().chain(["mods"]).any(|name| {
            let folder = path.join(name);
            plain_directory(&folder) && fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some())
        })
}

fn read_profile<T: serde::de::DeserializeOwned>(file: &Path) -> Option<T> {
    let meta = fs::symlink_metadata(file).ok()?;
    if !meta.is_file() || is_reparse_or_symlink(&meta) || meta.len() > 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

fn game_profile(name: String, minecraft: &str, kind: &str, pin: Option<String>) -> Option<Profile> {
    let loader = Loader::from_name(&kind.to_ascii_lowercase())?;
    if !valid_version(minecraft) || name.trim().is_empty() {
        return None;
    }
    let mut configuration = InstanceConfiguration::new(minecraft.into(), loader);
    if let Some(mut version) = pin.filter(|v| valid_version(v)) {
        if loader == Loader::Forge && !version.starts_with(&format!("{minecraft}-")) {
            version = format!("{minecraft}-{version}");
        }
        configuration.preferred_loader_version = Some(version.as_str().into());
    }
    Some(Profile {
        name,
        configuration,
        contents: Contents::Game,
    })
}

fn oneclient_profile(path: &Path) -> Option<Profile> {
    let cluster: Cluster = read_profile(&path.join(".instance.json"))?;
    // OneClient pre-creates empty presets for versions the player has never used.
    if cluster.user_created == Some(false) && !has_local_content(path) {
        return None;
    }
    game_profile(cluster.name, &cluster.mc_version, &cluster.mc_loader, cluster.mc_loader_version)
}

#[derive(Deserialize)]
struct DawnProfile {
    #[serde(alias = "displayName")]
    name: Option<String>,
    #[serde(rename = "minecraftVersion", alias = "gameVersion", alias = "minecraftVersionId")]
    minecraft: String,
    loader: DawnLoader,
}

#[derive(Deserialize)]
struct DawnLoader {
    kind: String,
    version: Option<String>,
}

fn dawn_profile(path: &Path) -> Option<Profile> {
    let profile: DawnProfile = read_profile(&path.join("profile.json"))?;
    let name = profile
        .name
        .unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    game_profile(name, &profile.minecraft, &profile.loader.kind, profile.loader.version)
}

fn in_minecraft(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str().eq_ignore_ascii_case(".minecraft"))
}

fn profiles(launcher: OtherLauncher, root: &Path) -> HashMap<Arc<Path>, Profile> {
    let mut profiles = HashMap::new();
    if in_minecraft(root) || !plain_directory(root) || !fs::canonicalize(root).is_ok_and(|path| !in_minecraft(&path)) {
        return profiles;
    }
    let collection = |container: &str| {
        let base = if root.ends_with(container) {
            root.to_owned()
        } else {
            root.join(container)
        };
        folders(&base)
    };
    match launcher {
        OtherLauncher::Lunar => {
            for folder in collection("profiles") {
                for mods in folders(&folder.join("mods")) {
                    if let Some(profile) = mod_profile(launcher, &mods) {
                        profiles.insert(mods.into(), profile);
                    }
                }
            }
        },
        OtherLauncher::Dawn => {
            for folder in collection("profiles") {
                let game = folder.join("private-game-content");
                if plain_directory(&game)
                    && let Some(profile) = dawn_profile(&folder)
                {
                    profiles.insert(game.into(), profile);
                }
            }
            for folder in collection("user-mods") {
                if let Some(profile) = mod_profile(launcher, &folder) {
                    profiles.insert(folder.into(), profile);
                }
            }
        },
        OtherLauncher::OneClient => {
            for folder in collection("clusters") {
                if let Some(profile) = oneclient_profile(&folder) {
                    profiles.insert(folder.into(), profile);
                }
            }
        },
        _ => return profiles,
    }
    profiles.retain(|_, profile| {
        profile.name = sanitize_filename::sanitize_with_options(
            profile.name.trim(),
            sanitize_filename::Options {
                windows: true,
                ..Default::default()
            },
        );
        !profile.name.starts_with('.') && crate::fs::is_single_component_path_str(&profile.name)
    });
    profiles
}

pub(super) fn detect(launcher: OtherLauncher, root: Arc<Path>) -> Option<ImportFromOtherLauncherJob> {
    let display_names: HashMap<_, _> = profiles(launcher, &root)
        .into_iter()
        .map(|(path, profile)| (path, Arc::<str>::from(profile.name)))
        .collect();
    let mut paths: Vec<_> = display_names.keys().cloned().collect();
    paths.sort_by(|a, b| display_names[a].cmp(&display_names[b]).then(a.cmp(b)));
    (!paths.is_empty()).then_some(ImportFromOtherLauncherJob {
        root,
        paths,
        display_names,
        import_accounts: false,
    })
}

fn copy_mods(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        // Lunar's dependencies/ contains extracted copies of nested jars.
        if mod_file(&entry.path()) {
            fs::copy(entry.path(), destination.join(entry.file_name()))?;
        }
    }
    Ok(())
}

fn copy_game(source: &Path, game: &Path) -> Result<()> {
    let mods = source.join("mods");
    if plain_directory(&mods) {
        copy_mods(&mods, &game.join("mods"))?;
    }
    for file in GAME_FILES {
        if plain_file(&source.join(file)) {
            fs::copy(source.join(file), game.join(file))?;
        }
    }
    for &folder in GAME_FOLDERS {
        let from = source.join(folder);
        if !plain_directory(&from) {
            continue;
        }
        let to = game.join(if folder == "worlds" { "saves" } else { folder });
        let mut entries = walkdir::WalkDir::new(&from).follow_root_links(false).into_iter();
        while let Some(entry) = entries.next() {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            if is_reparse_or_symlink(&meta) {
                if entry.file_type().is_dir() {
                    entries.skip_current_dir();
                }
                continue;
            }
            let target = to.join(entry.path().strip_prefix(&from)?);
            if meta.is_dir() {
                if entry.depth() == 0 {
                    fs::create_dir_all(&target)?;
                } else {
                    fs::create_dir(&target)?;
                }
            } else if meta.is_file() {
                fs::copy(entry.path(), target)?;
            }
        }
    }
    Ok(())
}

fn import_profile(instances: &Path, source: &Path, profile: &Profile) -> Result<()> {
    fs::create_dir_all(instances)?;
    ensure!(plain_directory(instances), "The instances directory is linked");
    ensure!(
        !fs::canonicalize(instances)?.starts_with(fs::canonicalize(source)?),
        "Overlapping directories"
    );
    // Reserve a fresh directory. Only publish the configuration after the full copy succeeds.
    let target = instances.join(crate::fs::unique_name(instances, &profile.name, true).as_ref());
    fs::create_dir(&target)?;
    let cleanup = scopeguard::guard(target, |target| {
        if target.parent() == Some(instances) && plain_directory(instances) && plain_directory(&target) {
            let _ = fs::remove_dir_all(target);
        }
    });
    let game = cleanup.join(".minecraft");
    fs::create_dir(&game)?;
    match profile.contents {
        Contents::Game => copy_game(source, &game)?,
        Contents::Mods => copy_mods(source, &game.join("mods"))?,
    }
    crate::fs::write_safe(&cleanup.join("info_v1.json"), &serde_json::to_vec(&profile.configuration)?)?;
    scopeguard::ScopeGuard::into_inner(cleanup);
    Ok(())
}

pub(super) fn import(instances: &Path, launcher: OtherLauncher, job: ImportFromOtherLauncherJob, action: ModalAction) {
    // Rescan so stale selections and paths outside the chosen root cannot be imported.
    let mut available = profiles(launcher, &job.root);
    let tracker = action.push_tracker("Importing instances".into());
    tracker.set_total(job.paths.len());
    let mut errors = Vec::new();
    for path in job.paths {
        let result = available
            .remove(&path)
            .context("This profile is no longer available")
            .and_then(|profile| import_profile(instances, &path, &profile));
        if let Err(error) = result {
            let name = job.display_names.get(&path).map_or(launcher.name(), |name| name.as_ref());
            errors.push(format!("{name}: {error}"));
        }
        tracker.add_count(1);
    }
    if errors.is_empty() {
        tracker.set_finished(ProgressTrackerFinishType::Normal);
        action.set_finished();
    } else {
        tracker.set_finished(ProgressTrackerFinishType::Error);
        action.set_finished_with_error(errors.join("\n").into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use OtherLauncher::{Dawn, Lunar, OneClient};

    fn fixture() -> impl std::ops::Deref<Target = PathBuf> {
        let base = std::env::temp_dir();
        let root = base.join(format!("aurora-client-import-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        scopeguard::guard(root, move |root| {
            assert_eq!(root.parent(), Some(base.as_path()));
            assert!(plain_directory(&root));
            fs::remove_dir_all(root).unwrap();
        })
    }

    fn put(root: &Path, file: &str, contents: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn configuration(instance: &Path) -> InstanceConfiguration {
        serde_json::from_slice(&fs::read(instance.join("info_v1.json")).unwrap()).unwrap()
    }

    #[test]
    fn lunar_keeps_versions_separate_and_copies_only_selected_mods() {
        let root = fixture();
        let mods = root.join("profiles/1.21/mods/fabric-1.21.11");
        put(&mods, "sodium.jar", "mod");
        put(&mods, "other.jar.disabled", "disabled");
        put(&mods, "dependencies/nested.jar", "duplicate");
        put(&mods, "accounts.json", "private");
        put(&root, "profiles/1.21/mods/forge-1.21.1/other.jar", "other");
        put(&root, "profiles/26/mods/fabric-26.2/dependencies/unused.jar", "unused");
        let mut job = super::super::get_import_from_other_launcher_job(Lunar, root.as_path().into()).unwrap();
        assert!(!job.import_accounts);
        assert_eq!(job.paths.len(), 2);
        job.paths.retain(|path| **path == mods);
        let instances = root.join("instances");
        let action = ModalAction::default();
        import(&instances, Lunar, job, action.clone());
        assert!(action.get_error_message().is_none());
        assert_eq!(fs::read_dir(&instances).unwrap().count(), 1);
        let instance = instances.join("Lunar Client 1.21.11 Fabric");
        let config = configuration(&instance);
        assert_eq!(config.loader, Loader::Fabric);
        assert_eq!(config.minecraft_version.as_str(), "1.21.11");
        let copied = instance.join(".minecraft/mods");
        assert_eq!(fs::read_dir(&copied).unwrap().count(), 2);
        assert!(copied.join("other.jar.disabled").exists());
        fs::write(copied.join("sodium.jar"), "changed").unwrap();
        assert_eq!(fs::read_to_string(mods.join("sodium.jar")).unwrap(), "mod");
    }

    #[test]
    fn dawn_imports_private_profile_files_and_ignores_shared_content() {
        let root = fixture();
        let profile = root.join("profiles/dawn-performance");
        put(
            &profile,
            "profile.json",
            r#"{"name":"Performance","minecraftVersion":"26.2","loader":{"kind":"Fabric","version":"0.19.3"}}"#,
        );
        put(&profile, "private-game-content/mods/local.jar", "local");
        put(&profile, "private-game-content/resourcepacks/pack.zip", "pack");
        put(&root, "auto-sync/groups/default/options.txt", "shared");
        put(&root, "cache/mods/managed.jar", "managed");
        let job = detect(Dawn, root.as_path().into()).unwrap();
        assert!(!job.import_accounts);
        assert_eq!(job.paths.len(), 1);
        let instances = root.join("instances");
        import(&instances, Dawn, job, ModalAction::default());
        let instance = instances.join("Performance");
        let config = configuration(&instance);
        assert_eq!(config.minecraft_version.as_str(), "26.2");
        assert_eq!(config.loader, Loader::Fabric);
        assert_eq!(config.preferred_loader_version.unwrap().as_str(), "0.19.3");
        let game = instance.join(".minecraft");
        assert!(game.join("mods/local.jar").is_file());
        assert!(game.join("resourcepacks/pack.zip").is_file());
        assert!(!game.join("options.txt").exists());
        assert!(!game.join("mods/managed.jar").exists());
    }

    #[test]
    fn feather_detects_legacy_and_modern_loaders_and_preserves_existing_instances() {
        let root = fixture();
        let mods = root.join("user-mods");
        for folder in ["1.8.9", "1.21-fabric", "26.2-feather-fabric", "unknown", "1.20-quilt"] {
            put(&mods, &format!("{folder}/example.jar"), "mod");
        }
        let job = detect(Dawn, mods.into()).unwrap();
        assert_eq!(job.paths.len(), 3);
        let instances = root.join("instances");
        put(&instances, "Feather Client 1.21 Fabric/keep", "existing");
        import(&instances, Dawn, job, ModalAction::default());
        assert_eq!(configuration(&instances.join("Feather Client 1.8.9 Forge")).loader, Loader::Forge);
        assert_eq!(configuration(&instances.join("Feather Client 26.2 Fabric")).loader, Loader::Fabric);
        assert!(instances.join("Feather Client 1.21 Fabric (1)/.minecraft/mods/example.jar").exists());
        assert_eq!(fs::read_to_string(instances.join("Feather Client 1.21 Fabric/keep")).unwrap(), "existing");
    }

    #[test]
    fn oneclient_uses_cluster_metadata_and_only_local_game_data() {
        let root = fixture();
        let cluster = root.join("clusters/opaque");
        put(
            &cluster,
            ".instance.json",
            r#"{"name":"Sky","mc_version":"26.3","mc_loader":"Fabric","mc_loader_version":"0.20.1","user_created":false}"#,
        );
        put(&cluster, "mods/mod.jar", "mod");
        put(&cluster, "config/settings.json", "{}");
        put(&cluster, "worlds/Island/level.dat", "world");
        put(&cluster, "options.txt", "options");
        put(&cluster, "auth.json", "private");
        put(&cluster, ".oneclient/state", "managed");
        put(
            &root,
            "clusters/1.8.9 Fabric/.instance.json",
            r#"{"name":"Legacy","mc_version":"1.8.9","mc_loader":"Ornithe"}"#,
        );
        put(
            &root,
            "clusters/empty/.instance.json",
            r#"{"name":"Preset","mc_version":"26.2","mc_loader":"Fabric","user_created":false}"#,
        );
        put(&root, "clusters/bad/.instance.json", "{");
        put(
            &root,
            "clusters/escape/.instance.json",
            r#"{"name":"Outside","mc_version":"1/../../other","mc_loader":"Forge"}"#,
        );
        let job = detect(OneClient, root.as_path().into()).unwrap();
        assert_eq!(job.paths.len(), 1);
        assert_eq!(&*job.display_names[cluster.as_path()], "Sky");
        let instances = root.join("instances");
        import(&instances, OneClient, job, ModalAction::default());
        let config = configuration(&instances.join("Sky"));
        assert_eq!(config.preferred_loader_version.unwrap().as_str(), "0.20.1");
        let game = instances.join("Sky/.minecraft");
        for item in [
            "mods/mod.jar",
            "config/settings.json",
            "saves/Island/level.dat",
            "options.txt",
        ] {
            assert!(game.join(item).is_file());
        }
        for item in ["auth.json", ".oneclient", ".instance.json"] {
            assert!(!game.join(item).exists());
        }
    }

    #[test]
    fn stale_or_unrelated_paths_cannot_create_an_instance() {
        let root = fixture();
        put(&root, "user-mods/1.21-fabric/mod.jar", "mod");
        let mut job = detect(Dawn, root.as_path().into()).unwrap();
        job.paths.push(root.join("outside").into());
        put(&root, "outside/other.jar", "other");
        fs::remove_file(root.join("user-mods/1.21-fabric/mod.jar")).unwrap();
        let action = ModalAction::default();
        import(&root.join("instances"), Dawn, job, action.clone());
        assert!(action.get_error_message().is_some());
        assert!(!root.join("instances").exists());
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn links_cannot_redirect_discovery_or_world_copies() {
        let root = fixture();
        let cluster = root.join("clusters/local");
        put(
            &cluster,
            ".instance.json",
            r#"{"name":"Local","mc_version":"1.21","mc_loader":"Vanilla"}"#,
        );
        put(&cluster, "saves/Local/level.dat", "world");
        put(&root, "outside/other.jar", "other");
        let links = [cluster.join("saves/Linked"), root.join("user-mods/1.21-fabric")];
        fs::create_dir(root.join("user-mods")).unwrap();
        for link in &links {
            #[cfg(windows)]
            junction::create(root.join("outside"), link).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(root.join("outside"), link).unwrap();
        }
        assert!(detect(Dawn, root.as_path().into()).is_none());
        let job = detect(OneClient, root.join("clusters").into()).unwrap();
        let instances = root.join("instances");
        import(&instances, OneClient, job, ModalAction::default());
        assert!(instances.join("Local/.minecraft/saves/Local/level.dat").exists());
        assert!(!instances.join("Local/.minecraft/saves/Linked").exists());
        #[cfg(windows)]
        for link in links {
            junction::delete(link).unwrap();
        }
    }
}
