//! One-way import from Aurora Launcher 2.x (`com.aurora.launcher.native-preview`).
//!
//! 2.x data is only read, never modified. Each instance root is the 2.x game directory, so it is copied into the new
//! instance's `.minecraft`, minus launcher-managed state that this launcher rebuilds. Accounts are imported by name
//! only; their credentials stay in 2.x's Windows Credential Manager entries and each account signs in again.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{
    import::ImportFromOtherLauncherJob,
    modal_action::{ModalAction, ProgressTrackerFinishType},
};
use schema::{
    instance::{
        InstanceConfiguration, InstanceJvmBinaryConfiguration, InstanceJvmFlagsConfiguration, InstanceMemoryConfiguration,
        InstanceWindowConfiguration, PerformanceMode,
    },
    loader::Loader,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::{BackendState, account::BackendAccount, instance::InstanceStats, playtime_history};

/// Registry schemas this importer understands; 2.8.x writes 6.
const SUPPORTED_SCHEMAS: std::ops::RangeInclusive<u32> = 4..=6;

/// Top-level instance entries owned by 2.x itself. Everything else at an instance root is user or mod data.
const SKIPPED_ENTRIES: &[&str] = &[
    // Rebuildable game installation (libraries, assets, natives) and 2.x install state.
    "game",
    "aurora-installed.json",
    "aurora-release.json",
    "aurora-retained.json",
    "content-managed.json",
    "provider-content.json",
    "pack-installed.json",
    "pack-install-pending.json",
    ".offline-launch-plan.json",
    ".install-operation.json",
    ".install-history",
    ".install-staging",
    ".game-install.lock",
    ".instance-operation.lock",
    // The custom icon is imported separately.
    "icon.png",
    "icon.webp",
    "icon.jpg",
    "logs",
    "crash-reports",
    // Saved credentials of the In-Game Account Switcher mod; credentials are never copied between launchers.
    "_IAS_ACCOUNTS_DO_NOT_SEND_TO_ANYONE",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registry {
    schema_version: u32,
    instances: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceRecord {
    id: String,
    display_name: String,
    installed: Installed,
    #[serde(default)]
    configuration: Option<Configuration>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Installed {
    minecraft_version: String,
    platform: Platform,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Platform {
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Configuration {
    #[serde(default)]
    loader: Option<LoaderSelection>,
    #[serde(default)]
    memory_mib: Option<u32>,
    #[serde(default)]
    additional_jvm_arguments: Option<String>,
    #[serde(default)]
    java: Option<JavaSelection>,
    /// `efficient`, `balanced`, `performance` or `custom`.
    #[serde(default)]
    performance_mode: Option<String>,
    #[serde(default)]
    window: Option<WindowSize>,
    #[serde(default)]
    fullscreen: bool,
}

#[derive(Deserialize, Clone, Copy)]
struct WindowSize {
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
struct LoaderSelection {
    #[serde(default)]
    policy: Option<LoaderPolicy>,
}

#[derive(Deserialize)]
struct LoaderPolicy {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
struct JavaSelection {
    kind: String,
    #[serde(default)]
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accounts {
    #[serde(default)]
    selected_account_id: Option<String>,
    accounts: Vec<Account>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    account_id: String,
    minecraft_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GameplayHistory {
    #[serde(default)]
    sessions: Vec<Session>,
    #[serde(default)]
    archive: Vec<DayTotal>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    instance: String,
    started_at: u64,
    #[serde(default)]
    ended_at: Option<u64>,
    duration_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DayTotal {
    instance: String,
    /// The UTC day (days since the Unix epoch) the archived time belongs to.
    #[serde(default)]
    day: Option<u64>,
    duration_ms: u64,
}

fn read_registry(root: &Path) -> Option<Registry> {
    let bytes = std::fs::read(root.join("launcher").join("instances.json")).ok()?;
    let registry: Registry = serde_json::from_slice(&bytes).ok()?;
    SUPPORTED_SCHEMAS.contains(&registry.schema_version).then_some(registry)
}

/// Instance ids are 2.x's validated opaque UUIDs; anything else is ignored rather than turned into a path.
fn valid_instance_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Detects a 2.x data directory and lists its instances by display name.
pub fn detect(root: Arc<Path>) -> Option<ImportFromOtherLauncherJob> {
    let registry = read_registry(&root)?;
    let mut paths = Vec::new();
    let mut display_names = HashMap::new();
    for value in registry.instances {
        let Ok(record) = serde_json::from_value::<InstanceRecord>(value) else {
            continue;
        };
        if !valid_instance_id(&record.id) {
            continue;
        }
        let path: Arc<Path> = root.join("instances").join(&record.id).into();
        if path.is_dir() {
            display_names.insert(path.clone(), Arc::from(record.display_name));
            paths.push(path);
        }
    }
    Some(ImportFromOtherLauncherJob {
        import_accounts: root.join("launcher").join("accounts.json").is_file(),
        paths,
        display_names,
        root,
    })
}

pub fn import_from_aurora2(backend: &BackendState, import_job: ImportFromOtherLauncherJob, modal_action: ModalAction) {
    if import_job.import_accounts {
        import_accounts(backend, &import_job.root, &modal_action);
    }
    match read_registry(&import_job.root) {
        Some(registry) => import_instances(backend, &import_job, registry, &modal_action),
        None if !import_job.paths.is_empty() => {
            modal_action.set_finished_with_error("The Aurora Launcher 2.x instance list could not be read".into());
            return;
        },
        None => {},
    }
    modal_action.set_finished();
}

fn import_accounts(backend: &BackendState, root: &Path, modal_action: &ModalAction) {
    let tracker = modal_action.push_tracker("Importing accounts".into());
    let accounts = std::fs::read(root.join("launcher").join("accounts.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Accounts>(&bytes).ok());
    let Some(accounts) = accounts else {
        tracker.set_finished(ProgressTrackerFinishType::Error);
        return;
    };
    tracker.set_total(accounts.accounts.len());

    let selected = accounts.selected_account_id.as_deref().and_then(|id| Uuid::try_parse(id).ok());
    backend.account_info.write().modify(|info| {
        for account in &accounts.accounts {
            tracker.add_count(1);
            let Ok(id) = Uuid::try_parse(&account.account_id) else {
                continue;
            };
            let username: Arc<str> = account.minecraft_name.as_str().into();
            match info.accounts.get_mut(&id) {
                Some(existing) => existing.username = username,
                None => {
                    info.accounts.insert(id, BackendAccount { username, offline: false, head: None });
                },
            }
            if selected == Some(id) && info.selected_account.is_none() {
                info.selected_account = Some(id);
            }
        }
    });
    tracker.set_finished(ProgressTrackerFinishType::Normal);
}

fn import_instances(backend: &BackendState, job: &ImportFromOtherLauncherJob, registry: Registry, modal_action: &ModalAction) {
    let records: HashMap<String, InstanceRecord> = registry
        .instances
        .into_iter()
        .filter_map(|value| serde_json::from_value::<InstanceRecord>(value).ok())
        .filter(|record| valid_instance_id(&record.id))
        .map(|record| (record.id.clone(), record))
        .collect();
    let history = std::fs::read(job.root.join("launcher").join("gameplay-history.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<GameplayHistory>(&bytes).ok());
    let icons = read_icons(&job.root);

    let all_tracker = modal_action.push_tracker("Importing instances".into());
    all_tracker.set_total(job.paths.len());

    for source in &job.paths {
        let record = source.file_name().and_then(|id| records.get(id.to_str()?));
        let title = match record {
            Some(record) => format!("Importing {}", record.display_name),
            None => format!("Importing {}", source.display()),
        };
        let tracker = modal_action.push_tracker(title.into());

        let result = record.ok_or_else(|| "it is not in the 2.x instance list".to_owned()).and_then(|record| {
            // Only folders inside the detected 2.x instances directory are ever read.
            if source.parent() != Some(job.root.join("instances").as_path()) {
                return Err("it is outside the 2.x data directory".into());
            }
            let icon = icons.get(&record.id).map(String::as_str);
            import_instance(backend, source, record, history.as_ref(), icon, &|done, total| {
                tracker.set_total(total);
                tracker.set_count(done);
            })
        });
        match result {
            Ok(()) => tracker.set_finished(ProgressTrackerFinishType::Fast),
            Err(error) => {
                log::warn!("Skipping 2.x instance {}: {error}", source.display());
                backend.send.send_warning(format!("Skipped an Aurora Launcher 2.x instance: {error}"));
                tracker.set_finished(ProgressTrackerFinishType::Error);
            },
        }
        all_tracker.add_count(1);
    }
    all_tracker.set_finished(ProgressTrackerFinishType::Normal);
}

fn import_instance(
    backend: &BackendState,
    source: &Path,
    record: &InstanceRecord,
    history: Option<&GameplayHistory>,
    icon: Option<&str>,
    progress: &dyn Fn(usize, usize),
) -> Result<(), String> {
    let name = &record.display_name;
    let mut configuration = configuration(record)?;
    // A 2.x icon is a Material Symbol name; a custom icon.png, copied below, still takes precedence.
    if let Some(icon) = icon {
        configuration.instance_fallback_icon = Some(format!("symbol:{icon}").as_str().into());
    }
    let configuration_bytes = serde_json::to_vec(&configuration).map_err(|_| format!("{name}'s settings could not be saved"))?;

    let sanitized = sanitize_filename::sanitize_with_options(name, sanitize_filename::Options { windows: true, ..Default::default() });
    let sanitized = if sanitized.trim().is_empty() { "Aurora 2.x instance".to_owned() } else { sanitized };
    let instances_dir = &backend.directories.instances_dir;
    let folder_name = crate::fs::unique_name(instances_dir, &sanitized, true).into_owned();
    let target = instances_dir.join(&folder_name);
    let dot_minecraft = target.join(".minecraft");
    std::fs::create_dir_all(&dot_minecraft).map_err(|error| format!("{name} could not be created: {error}"))?;

    let entries: Vec<_> = std::fs::read_dir(source)
        .map_err(|error| format!("{name} could not be read: {error}"))?
        .filter_map(Result::ok)
        .filter(|entry| {
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            !SKIPPED_ENTRIES.contains(&file_name.as_ref()) && !file_name.starts_with(".aurora-")
        })
        .collect();
    for (index, entry) in entries.iter().enumerate() {
        progress(index, entries.len());
        let from = entry.path();
        let to = dot_minecraft.join(entry.file_name());
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Copies only; the 2.x source is never moved, linked or modified.
        let copied = if file_type.is_dir() {
            std::fs::create_dir_all(&to).and_then(|()| crate::fs::copy_content_recursive(&from, &to, false, &|_, _| {}))
        } else if file_type.is_file() {
            std::fs::copy(&from, &to).map(|_| ())
        } else {
            Ok(())
        };
        if let Err(error) = copied {
            log::warn!("Could not copy {} from 2.x: {error}", from.display());
        }
    }
    progress(entries.len(), entries.len());

    let icon = source.join("icon.png");
    if icon.is_file() {
        _ = std::fs::copy(&icon, target.join("icon.png"));
    }

    let stats = history.map(|history| stats(history, &record.id)).unwrap_or_default();
    if stats != InstanceStats::default()
        && let Ok(stats_bytes) = serde_json::to_vec(&stats)
    {
        _ = crate::fs::write_safe(&target.join("stats_v1.json"), &stats_bytes);
    }
    // info_v1.json is written last: until then Pandora does not treat the folder as a finished instance.
    crate::fs::write_safe(&target.join("info_v1.json"), &configuration_bytes)
        .map_err(|error| format!("{name}'s settings could not be saved: {error}"))
}

fn configuration(record: &InstanceRecord) -> Result<InstanceConfiguration, String> {
    let name = &record.display_name;
    let loader = match record.installed.platform.kind.as_str() {
        "vanilla" => Loader::Vanilla,
        "fabric" => Loader::Fabric,
        "forge" => Loader::Forge,
        "neoForge" => Loader::NeoForge,
        other => return Err(format!("{name} uses {other}, which this launcher does not support")),
    };
    let mut configuration = InstanceConfiguration::new(record.installed.minecraft_version.as_str().into(), loader);
    let Some(settings) = &record.configuration else {
        return Ok(configuration);
    };

    // An automatic 2.x loader policy matches this launcher's default of launching the latest stable loader.
    if let Some(policy) = settings.loader.as_ref().and_then(|loader| loader.policy.as_ref())
        && policy.kind == "pinned"
        && let Some(version) = &policy.version
    {
        configuration.preferred_loader_version = Some(version.as_str().into());
    }
    if let Some(memory) = settings.memory_mib {
        configuration.memory = Some(InstanceMemoryConfiguration { enabled: true, min: memory.min(512), max: memory });
    }
    if let Some(arguments) = settings.additional_jvm_arguments.as_deref().map(str::trim).filter(|arguments| !arguments.is_empty()) {
        configuration.jvm_flags = Some(InstanceJvmFlagsConfiguration { enabled: true, flags: arguments.into() });
    }
    if let Some(java) = &settings.java
        && java.kind == "custom"
        && let Some(path) = &java.path
    {
        configuration.jvm_binary = Some(InstanceJvmBinaryConfiguration { enabled: true, path: Some(path.as_path().into()) });
    }
    // 2.x's Custom mode only meant "my own JVM arguments", which carry over as JVM flags.
    configuration.performance_mode = match settings.performance_mode.as_deref() {
        Some("efficient") => PerformanceMode::Efficient,
        Some("performance") => PerformanceMode::Performance,
        _ => PerformanceMode::Balanced,
    };
    let window = InstanceWindowConfiguration {
        width: settings.window.map(|window| window.width),
        height: settings.window.map(|window| window.height),
        fullscreen: settings.fullscreen,
    };
    configuration.window = (!window.is_default()).then_some(window);
    Ok(configuration)
}

/// The Material Symbol each 2.x instance chose (`launcher/instance-icons.json`), by instance id. Names that are not
/// plain symbol names are dropped; a missing or unreadable file means no icons.
fn read_icons(root: &Path) -> HashMap<String, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct IconDocument {
        schema_version: u32,
        #[serde(default)]
        icons: HashMap<String, String>,
    }

    let Some(document) = std::fs::read(root.join("launcher").join("instance-icons.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<IconDocument>(&bytes).ok())
    else {
        return HashMap::new();
    };
    if document.schema_version != 1 {
        return HashMap::new();
    }
    document
        .icons
        .into_iter()
        .filter(|(id, name)| {
            valid_instance_id(id)
                && (1..=64).contains(&name.len())
                && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
        .collect()
}

fn stats(history: &GameplayHistory, id: &str) -> InstanceStats {
    let sessions: Vec<&Session> = history.sessions.iter().filter(|session| session.instance == id).collect();
    let archived: u64 = history.archive.iter().filter(|day| day.instance == id).map(|day| day.duration_ms).sum();
    let played: u64 = sessions.iter().map(|session| session.duration_ms).sum::<u64>() + archived;
    let last_played = sessions.iter().map(|session| session.ended_at.unwrap_or(session.started_at)).max();

    // 2.x buckets by UTC day too, so its history carries over as is; the next session prunes old days.
    let mut daily_playtime_secs = std::collections::BTreeMap::new();
    for day in history.archive.iter().filter(|day| day.instance == id) {
        if let Some(index) = day.day {
            *daily_playtime_secs.entry(index).or_default() += day.duration_ms / 1000;
        }
    }
    for session in &sessions {
        playtime_history::add(&mut daily_playtime_secs, session.started_at, session.duration_ms / 1000);
    }
    daily_playtime_secs.retain(|_, secs| *secs > 0);

    InstanceStats {
        total_playtime_secs: played / 1000,
        session_count: sessions.len() as u64,
        last_played_unix_ms: last_played.map(|seconds| seconds.saturating_mul(1000) as i64),
        daily_playtime_secs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(json: serde_json::Value) -> InstanceRecord {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn maps_2x_settings() {
        let fabric = record(serde_json::json!({
            "id": "311ec473933d43d09d5904b9fa17c763",
            "displayName": "Ephemera+Aurora",
            "state": "ready",
            "installed": {"minecraftVersion": "26.3", "platform": {"kind": "fabric", "version": "0.20.1"}, "aurora": null},
            "configuration": {
                "minecraftVersion": "26.3", "auroraEnabled": true,
                "loader": {"kind": "fabric", "policy": {"type": "pinned", "version": "0.20.1"}},
                "memoryMib": 6144, "additionalJvmArguments": " -XX:+UseZGC ", "window": null,
                "java": {"kind": "custom", "path": "C:/Java/bin/javaw.exe"}, "ephemeraEnabled": true
            }
        }));
        let configuration = super::configuration(&fabric).unwrap();
        assert_eq!(configuration.loader, Loader::Fabric);
        assert_eq!(configuration.minecraft_version.as_str(), "26.3");
        assert_eq!(configuration.preferred_loader_version.as_deref(), Some("0.20.1"));
        let memory = configuration.memory.unwrap();
        assert_eq!((memory.enabled, memory.min, memory.max), (true, 512, 6144));
        assert_eq!(&*configuration.jvm_flags.unwrap().flags, "-XX:+UseZGC");
        assert_eq!(configuration.jvm_binary.unwrap().path.as_deref(), Some(Path::new("C:/Java/bin/javaw.exe")));
        assert_eq!(configuration.performance_mode, PerformanceMode::Balanced);
        assert!(configuration.window.is_none());

        let tuned = record(serde_json::json!({
            "id": "t", "displayName": "Tuned",
            "installed": {"minecraftVersion": "26.3", "platform": {"kind": "vanilla"}},
            "configuration": {
                "loader": {"kind": "vanilla"}, "memoryMib": 4096, "additionalJvmArguments": "",
                "performanceMode": "performance", "window": {"width": 1920, "height": 1080}, "fullscreen": true
            }
        }));
        let configuration = super::configuration(&tuned).unwrap();
        assert_eq!(configuration.performance_mode, PerformanceMode::Performance);
        let window = configuration.window.unwrap();
        assert_eq!((window.size(), window.fullscreen), (Some((1920, 1080)), true));

        let automatic = record(serde_json::json!({
            "id": "a", "displayName": "Vanilla",
            "installed": {"minecraftVersion": "1.21.11", "platform": {"kind": "vanilla"}},
            "configuration": {"loader": {"kind": "vanilla"}, "memoryMib": 2048, "additionalJvmArguments": ""}
        }));
        let configuration = super::configuration(&automatic).unwrap();
        assert_eq!(configuration.loader, Loader::Vanilla);
        assert!(configuration.preferred_loader_version.is_none() && configuration.jvm_flags.is_none());

        let quilt = record(serde_json::json!({
            "id": "q", "displayName": "Quilt", "installed": {"minecraftVersion": "1.21.11", "platform": {"kind": "quilt"}}
        }));
        assert!(super::configuration(&quilt).is_err());
    }

    #[test]
    fn sums_playtime_per_instance() {
        let history: GameplayHistory = serde_json::from_value(serde_json::json!({
            "schemaVersion": 2,
            "sessions": [
                {"instance": "a", "startedAt": 100, "endedAt": 160, "durationMs": 60000},
                {"instance": "a", "startedAt": 200, "endedAt": null, "durationMs": 30500},
                {"instance": "b", "startedAt": 300, "endedAt": 400, "durationMs": 100000}
            ],
            "archive": [{"day": 1, "instance": "a", "durationMs": 9500}]
        }))
        .unwrap();
        let stats = stats(&history, "a");
        assert_eq!(stats.total_playtime_secs, 100);
        assert_eq!(stats.session_count, 2);
        assert_eq!(stats.last_played_unix_ms, Some(200_000));
        assert_eq!(stats.daily_playtime_secs, std::collections::BTreeMap::from([(0, 90), (1, 9)]));
        assert_eq!(super::stats(&history, "missing"), InstanceStats::default());
    }

    #[test]
    fn reads_only_valid_2x_icons() {
        let root = std::env::temp_dir().join(format!("aurora2-icons-{}", std::process::id()));
        std::fs::create_dir_all(root.join("launcher")).unwrap();
        std::fs::write(
            root.join("launcher").join("instance-icons.json"),
            r#"{"schemaVersion":1,"icons":{"311ec473933d43d09d5904b9fa17c763":"auto_graph","000a4fb7dcf8473cb55b8047a312c3df":"../x","a/b":"speed"}}"#,
        )
        .unwrap();
        let icons = read_icons(&root);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(icons.len(), 1);
        assert_eq!(icons["311ec473933d43d09d5904b9fa17c763"], "auto_graph");
        assert!(read_icons(&root).is_empty());
    }

    #[test]
    fn only_opaque_ids_become_paths() {
        assert!(valid_instance_id("311ec473933d43d09d5904b9fa17c763"));
        for bad in ["", "..", "a/b", "a\\b", "C:", &"a".repeat(65)] {
            assert!(!valid_instance_id(bad), "{bad}");
        }
    }
}
