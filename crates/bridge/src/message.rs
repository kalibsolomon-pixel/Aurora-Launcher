use std::{
    collections::BTreeMap, ffi::OsString, path::{Path, PathBuf}, sync::{Arc, atomic::AtomicU8}
};

use schema::{
    backend_config::{BackendConfig, DiscordRichPresenceConfig, ProxyConfig}, instance::{
        InstanceConfiguration, InstanceJvmBinaryConfiguration, InstanceJvmFlagsConfiguration,
        InstanceLinuxWrapperConfiguration, InstanceMemoryConfiguration, InstanceSystemLibrariesConfiguration, InstanceWindowConfiguration, InstanceWrapperCommandConfiguration, PerformanceMode, UpdateChannel,
    }, loader::Loader, minecraft_profile::{MinecraftProfileCape, SkinVariant}, pandora_update::UpdatePrompt, quickplay::QuickplayPreset, unique_bytes::UniqueBytes
};
use ustr::Ustr;
use uuid::Uuid;

use crate::{
    account::Account, game_output::GameOutputLogLevel, import::{ImportFromOtherLauncherJob, OtherLauncher}, install::ContentInstall, instance::{
        ContentFolder, InstanceContentID, InstanceContentSummary, InstanceID, InstancePlaytime, InstanceServerSummary, InstanceStatus, InstanceWorldSummary
    }, manual_download::{ManualCurseforgeDownloadRequest}, meta::{MetadataRequest, MetadataResult}, modal_action::ModalAction, notify_signal::KeepAliveNotifySignalHandle,
};

/// Replaced when Competitive mode ends or the saved limit changes. The id prevents
/// a delayed menu action from applying to a later game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadSession {
    pub id: Uuid,
    pub saved: schema::backend_config::DownloadLimit,
    pub current: schema::backend_config::DownloadLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameplayControl {
    Save(schema::backend_config::CompetitiveConfig),
    SessionLimit(DownloadSession),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Zip,
    Modrinth,
    Curseforge,
}

#[derive(Debug, Clone)]
pub struct ExportModrinthOptions {
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub summary: Option<Arc<str>>,
}

#[derive(Debug, Clone)]
pub struct ExportCurseforgeOptions {
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub author: Option<Arc<str>>,
    pub recommended_ram: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub include_saves: bool,
    pub include_mods: bool,
    pub include_resourcepacks: bool,
    pub include_shaders: bool,
    pub include_configs: bool,
    pub include_screenshots: bool,
    pub include_backups: bool,
    pub include_logs: bool,
    pub include_cache: bool,
    pub include_synced: bool,
    pub modrinth: ExportModrinthOptions,
    pub curseforge: ExportCurseforgeOptions,
}

pub enum MessageToBackend {
    RequestMetadata {
        request: MetadataRequest,
        force_reload: bool,
    },
    CreateInstance {
        name: Ustr,
        version: Ustr,
        loader: Loader,
        icon: Option<EmbeddedOrRaw>,
    },
    /// A Fabric instance with Aurora Client, Fabric API, In-Game Account Switcher and optionally Ephemera.
    CreateAuroraInstance {
        name: Ustr,
        version: Ustr,
        include_ephemera: bool,
        icon: Option<EmbeddedOrRaw>,
        modal_action: ModalAction,
    },
    /// Inspects Aurora Client / Ephemera status and active mod conflicts on an instance.
    GetAuroraInstanceStatus {
        id: InstanceID,
        channel: tokio::sync::oneshot::Sender<Option<AuroraInstanceStatus>>,
    },
    /// Discovers and verifies the newest compatible release of an Aurora product and previews mod conflicts.
    PreviewAddAuroraProduct {
        id: InstanceID,
        product: AuroraProduct,
        channel: tokio::sync::oneshot::Sender<Result<AuroraAddPreview, Arc<str>>>,
    },
    /// Adds Aurora Client or Ephemera to an existing Fabric instance with the chosen conflict policy.
    AddAuroraProduct {
        id: InstanceID,
        product: AuroraProduct,
        conflict_resolution: AuroraConflictResolution,
        modal_action: ModalAction,
    },
    /// Inspects a pending Aurora Client or Ephemera update (release notes, SHA-256, loader change, conflicts) before applying.
    PreviewAuroraUpdate {
        id: InstanceID,
        content_id: InstanceContentID,
        channel: tokio::sync::oneshot::Sender<Result<AuroraUpdateReview, Arc<str>>>,
    },
    /// Applies a reviewed Aurora Client or Ephemera update, keeping the previous JAR for rollback and pruning old cached JARs.
    ApplyAuroraUpdate {
        id: InstanceID,
        content_id: InstanceContentID,
        conflict_resolution: AuroraConflictResolution,
        modal_action: ModalAction,
    },
    /// Restores the backed-up previous JAR for Aurora Client or Ephemera after an update.
    RollbackAuroraProduct {
        id: InstanceID,
        product: AuroraProduct,
        channel: tokio::sync::oneshot::Sender<Result<Arc<str>, Arc<str>>>,
    },
    /// Discards the stored rollback backup for Aurora Client or Ephemera without changing installed mods.
    DiscardAuroraRollback {
        id: InstanceID,
        product: AuroraProduct,
        channel: tokio::sync::oneshot::Sender<Result<(), Arc<str>>>,
    },
    /// Checks every instance for pending Aurora Client and Ephemera updates and reviews each one without changing
    /// any files (Update Center).
    PlanAuroraUpdates {
        channel: tokio::sync::oneshot::Sender<UpdateCenterPlan>,
    },
    /// Applies the selected reviewed updates one instance at a time through the transactional update path. Items name
    /// products rather than content IDs, which change whenever the mods folder reloads.
    ApplyAuroraUpdateBatch {
        items: Vec<(InstanceID, AuroraProduct)>,
        conflict_resolution: AuroraConflictResolution,
        modal_action: ModalAction,
        channel: tokio::sync::oneshot::Sender<Vec<UpdateCenterApplyResult>>,
    },
    /// Lists an instance's restore points (snapshots of `mods/` and `config/`), newest first.
    ListRestorePoints {
        id: InstanceID,
        channel: tokio::sync::oneshot::Sender<Result<Vec<RestorePointSummary>, Arc<str>>>,
    },
    /// Takes a restore point of an instance's `mods/` and `config/` (requires the instance to be stopped).
    CreateRestorePoint {
        id: InstanceID,
        label: Option<Arc<str>>,
        channel: tokio::sync::oneshot::Sender<Result<RestorePointSummary, Arc<str>>>,
    },
    /// Shows what restoring a restore point would change right now.
    PreviewRestorePoint {
        id: InstanceID,
        point_id: Arc<str>,
        channel: tokio::sync::oneshot::Sender<Result<RestorePointDiff, Arc<str>>>,
    },
    /// Restores `mods/` and `config/` from a restore point, keeping a `Before restore` point of the current state.
    RestoreRestorePoint {
        id: InstanceID,
        point_id: Arc<str>,
        channel: tokio::sync::oneshot::Sender<Result<RestorePointRestored, Arc<str>>>,
    },
    DeleteRestorePoint {
        id: InstanceID,
        point_id: Arc<str>,
        channel: tokio::sync::oneshot::Sender<Result<(), Arc<str>>>,
    },
    /// Runs an A/B benchmark on an instance and always restores its original mods and performance mode afterwards.
    RunBenchmark {
        id: InstanceID,
        request: BenchmarkRequest,
        modal_action: ModalAction,
        channel: tokio::sync::oneshot::Sender<Result<BenchmarkComparison, Arc<str>>>,
    },
    /// Recent A/B benchmark comparisons for an instance, newest first.
    GetBenchmarkHistory {
        id: InstanceID,
        channel: tokio::sync::oneshot::Sender<Vec<BenchmarkComparison>>,
    },
    /// Enables or disables mods in an instance's `mods/` folder by exact file name.
    SetModsEnabledByFilename {
        id: InstanceID,
        file_names: Vec<Arc<str>>,
        enabled: bool,
    },
    /// Several enable (`true`) or disable (`false`) changes applied in order as one operation.
    SetModsEnabled {
        id: InstanceID,
        changes: Vec<(Arc<str>, bool)>,
    },
    DeleteInstance {
        id: InstanceID,
    },
    DuplicateInstance {
        id: InstanceID,
        name: Ustr,
        modal_action: ModalAction,
    },
    ExportInstance {
        id: InstanceID,
        format: ExportFormat,
        options: ExportOptions,
        output: PathBuf,
        modal_action: ModalAction,
    },
    RenameInstance {
        id: InstanceID,
        name: Ustr,
    },
    SetInstanceMinecraftVersion {
        id: InstanceID,
        version: Ustr
    },
    SetInstanceLoader {
        id: InstanceID,
        loader: Loader
    },
    SetInstanceUpdateChannel {
        id: InstanceID,
        update_channel: UpdateChannel,
    },
    SetInstancePreferredAccount {
    	id: InstanceID,
     	account: Option<Uuid>,
    },
    SetInstancePreferredLoaderVersion {
        id: InstanceID,
        loader_version: Option<&'static str>
    },
    SetInstanceDisableFileSyncing {
        id: InstanceID,
        disable_file_syncing: bool,
    },
    SetInstanceSandboxing {
        id: InstanceID,
        sandbox: bool,
    },
    SetInstanceMemory {
        id: InstanceID,
        memory: InstanceMemoryConfiguration,
    },
    SetInstancePerformanceMode {
        id: InstanceID,
        mode: PerformanceMode,
    },
    SetInstanceReduceJavaWorkers {
        id: InstanceID,
        enabled: bool,
    },
    SetInstanceWindow {
        id: InstanceID,
        window: InstanceWindowConfiguration,
    },
    SetInstanceWrapperCommand {
        id: InstanceID,
        wrapper_command: InstanceWrapperCommandConfiguration,
    },
    SetInstanceJvmFlags {
        id: InstanceID,
        jvm_flags: InstanceJvmFlagsConfiguration,
    },
    SetInstanceJvmBinary {
        id: InstanceID,
        jvm_binary: InstanceJvmBinaryConfiguration,
    },
    SetInstanceLinuxWrapper {
        id: InstanceID,
        linux_wrapper: InstanceLinuxWrapperConfiguration,
    },
    SetInstanceSystemLibraries {
        id: InstanceID,
        system_libraries: InstanceSystemLibrariesConfiguration,
    },
    SetInstanceIcon {
        id: InstanceID,
        icon: Option<EmbeddedOrRaw>,
    },
    KillInstance {
        id: InstanceID,
    },
    StartInstanceByName {
        name: String,
        quick_play: Option<QuickPlayLaunch>
    },
    /// Checks whether an instance is ready to launch (account, custom Java, memory, quick play, mod conflicts).
    CheckPlayReadiness {
        id: InstanceID,
        quick_play: Option<QuickPlayLaunch>,
        channel: tokio::sync::oneshot::Sender<PlayReadinessResult>,
    },
    StartInstance {
        id: InstanceID,
        quick_play: Option<QuickPlayLaunch>,
        offline: bool,
        live_game_output: Option<tokio::sync::oneshot::Sender<tokio::sync::broadcast::Receiver<GameOutputMsg>>>,
        modal_action: ModalAction,
    },
    StartQuickplayInstance {
        preset: QuickplayPreset,
        minecraft_version: Ustr,
        quick_play: Option<QuickPlayLaunch>,
        live_game_output: Option<tokio::sync::oneshot::Sender<tokio::sync::broadcast::Receiver<GameOutputMsg>>>,
        modal_action: ModalAction,
    },
    RequestLoadWorlds {
        id: InstanceID,
    },
    /// Lists local ZIP backups for a singleplayer world on an instance.
    ListWorldBackups {
        id: InstanceID,
        world_dir: Arc<str>,
        channel: tokio::sync::oneshot::Sender<Result<Vec<WorldBackupSummary>, Arc<str>>>,
    },
    /// Creates a local ZIP backup of a singleplayer world (requires the instance to be stopped).
    CreateWorldBackup {
        id: InstanceID,
        world_dir: Arc<str>,
        label: Option<Arc<str>>,
        channel: tokio::sync::oneshot::Sender<Result<WorldBackupSummary, Arc<str>>>,
    },
    /// Atomically restores a local ZIP backup (automatically saving a `pre_restore` safety backup first).
    RestoreWorldBackup {
        id: InstanceID,
        world_dir: Arc<str>,
        backup_id: Arc<str>,
        channel: tokio::sync::oneshot::Sender<Result<Option<WorldBackupSummary>, Arc<str>>>,
    },
    /// Deletes a single local ZIP backup for a world.
    DeleteWorldBackup {
        id: InstanceID,
        world_dir: Arc<str>,
        backup_id: Arc<str>,
        channel: tokio::sync::oneshot::Sender<Result<(), Arc<str>>>,
    },
    RequestLoadServers {
        id: InstanceID,
    },
    CheckServerConnection {
        id: InstanceID,
        address: Arc<str>,
        channel: tokio::sync::oneshot::Sender<crate::instance::ConnectionCheck>,
    },
    ReorderServers {
        id: InstanceID,
        from_index: usize,
        to_index: usize,
    },
    RequestLoadContentFolder {
        id: InstanceID,
        content_folder: ContentFolder,
    },
    SetContentEnabled {
        id: InstanceID,
        content_ids: Vec<InstanceContentID>,
        enabled: bool,
    },
    SetContentChildEnabled {
        id: InstanceID,
        content_id: InstanceContentID,
        child_id: Option<Arc<str>>,
        child_name: Option<Arc<str>>,
        child_filename: Arc<str>,
        disabled_default: bool,
        enabled: bool,
    },
    DownloadContentChildren {
        id: InstanceID,
        content_id: InstanceContentID,
        modal_action: ModalAction,
    },
    DeleteContent {
        id: InstanceID,
        content_ids: Vec<InstanceContentID>,
    },
    InstallContent {
        content: ContentInstall,
        modal_action: ModalAction,
    },
    CreateInstanceFromFile {
        file: PathBuf,
        modal_action: ModalAction,
    },
    DownloadAllMetadata,
    UpdateCheck {
        instance: InstanceID,
        modal_action: ModalAction
    },
    UpdateContent {
        instance: InstanceID,
        content_id: InstanceContentID,
        modal_action: ModalAction,
    },
    UnzipModpack {
        id: InstanceID,
        content_id: InstanceContentID,
        modal_action: ModalAction,
    },
    Sleep5s,
    ReadLog {
        path: Arc<Path>,
        send: tokio::sync::mpsc::Sender<Arc<str>>
    },
    GetLogFiles {
        instance: InstanceID,
        channel: tokio::sync::oneshot::Sender<LogFiles>,
    },
    /// Runs local crash cause diagnosis on a specific log (or `latest.log`) plus the newest crash report.
    DiagnoseInstanceCrash {
        id: InstanceID,
        log_path: Option<Arc<Path>>,
        channel: tokio::sync::oneshot::Sender<Option<CrashDiagnosisSummary>>,
    },
    /// Loads the persisted Mod Bisect session for an instance, if one exists.
    GetBisectState {
        id: InstanceID,
        channel: tokio::sync::oneshot::Sender<Result<Option<BisectState>, Arc<str>>>,
    },
    /// Starts a new Mod Bisect binary-search session on an instance's mods folder.
    StartModBisect {
        id: InstanceID,
        channel: tokio::sync::oneshot::Sender<Result<BisectState, Arc<str>>>,
    },
    /// Records whether the current Mod Bisect test group crashed or worked.
    RecordModBisectOutcome {
        id: InstanceID,
        crashed: bool,
        channel: tokio::sync::oneshot::Sender<Result<BisectState, Arc<str>>>,
    },
    /// Reverts the previous Mod Bisect outcome.
    UndoModBisect {
        id: InstanceID,
        channel: tokio::sync::oneshot::Sender<Result<BisectState, Arc<str>>>,
    },
    /// Restores all mods (optionally keeping an isolated culprit disabled) and removes the bisect session.
    FinishModBisect {
        id: InstanceID,
        keep_culprit_disabled: bool,
        channel: tokio::sync::oneshot::Sender<Result<(), Arc<str>>>,
    },
    GetImportFromOtherLauncherJob {
        channel: tokio::sync::oneshot::Sender<Option<ImportFromOtherLauncherJob>>,
        launcher: OtherLauncher,
        path: Arc<Path>,
    },
    GetSyncState {
        channel: tokio::sync::oneshot::Sender<SyncState>,
    },
    GetBackendConfiguration {
        channel: tokio::sync::oneshot::Sender<BackendConfig>,
    },
    SetLaunchDefaults {
        memory: Option<InstanceMemoryConfiguration>,
        jvm_flags: Option<InstanceJvmFlagsConfiguration>,
        jvm_binary: Option<InstanceJvmBinaryConfiguration>,
    },
    /// Shares (or stops sharing) a file or folder within one sync group.
    SetSyncing {
        group: Arc<str>,
        target: Arc<str>,
        is_file: bool,
        value: bool,
    },
    CreateSyncGroup {
        name: Arc<str>,
    },
    RenameSyncGroup {
        group: Arc<str>,
        name: Arc<str>,
    },
    /// Removes a group. Its members stop syncing and each keeps a copy of what the group shared.
    DeleteSyncGroup {
        group: Arc<str>,
    },
    /// Makes `group` the one new instances join (or no group, with `value` false).
    SetSyncGroupJoinNew {
        group: Arc<str>,
        value: bool,
    },
    /// Moves an instance into a sync group, or out of syncing with `None`. Leaving a group keeps a copy of what it
    /// shared.
    SetInstanceSyncGroup {
        id: InstanceID,
        group: Option<Arc<str>>,
    },
    CleanupOldLogFiles {
        instance: InstanceID,
        channel: tokio::sync::oneshot::Sender<usize>,
    },
    UploadLogFile {
        path: Arc<Path>,
        modal_action: ModalAction,
    },
    AddNewAccount {
        modal_action: ModalAction,
    },
    AddOfflineAccount {
        name: Arc<str>,
        uuid: Uuid
    },
    SelectAccount {
        uuid: Uuid,
    },
    DeleteAccount {
        uuid: Uuid,
    },
    ReorderAccounts {
        from_index: usize,
        delta: isize,
    },
    SetProxyConfiguration {
        config: ProxyConfig,
    },
    SetProxyPassword {
        password: String,
    },
    SetDiscordRichPresence {
        config: DiscordRichPresenceConfig,
    },
    GameplayControl(GameplayControl),
    CreateInstanceShortcut {
        id: InstanceID,
        path: PathBuf
    },
    RelocateInstance {
        id: InstanceID,
        path: PathBuf
    },
    UpdateWindowReady,
    ConfigureUpdates {
        manual: bool,
        startup: bool,
    },
    ReleaseNotes {
        refresh: bool,
        channel: tokio::sync::oneshot::Sender<Vec<aurora::news::ProductNews>>,
    },
    InstallUpdate {
        update: UpdatePrompt,
        modal_action: ModalAction,
    },
    /// Manually checks for a newer signed Aurora Launcher release.
    CheckForLauncherUpdate {
        channel: tokio::sync::oneshot::Sender<Result<Option<UpdatePrompt>, Arc<str>>>,
    },
    /// Creates a Desktop or Start Menu shortcut to Aurora Launcher.
    CreateLauncherShortcut {
        location: LauncherShortcutLocation,
        channel: tokio::sync::oneshot::Sender<Result<Arc<str>, Arc<str>>>,
    },
    /// Inspects disk usage across instances, shared game files, caches, and managed Java runtimes.
    GetStorageOverview {
        channel: tokio::sync::oneshot::Sender<StorageOverview>,
    },
    /// Safely prunes selected reconstructable caches or managed Java runtimes (never touches user content).
    PruneStorage {
        options: StoragePruneOptions,
        channel: tokio::sync::oneshot::Sender<Result<StoragePruneReport, Arc<str>>>,
    },
    /// Runs a read-only health and integrity inspection on an instance (corrupt mod JARs, stale temp files, config).
    InspectInstanceRecovery {
        id: InstanceID,
        channel: tokio::sync::oneshot::Sender<Result<InstanceRecoveryReport, Arc<str>>>,
    },
    /// Safely resets reconstructable metadata/temp/corrupt shared cache files for an instance without touching user data.
    RunInstanceRecovery {
        id: InstanceID,
        reset_metadata: bool,
        clean_corrupt_shared_files: bool,
        channel: tokio::sync::oneshot::Sender<Result<RecoveryCleanupReport, Arc<str>>>,
    },
    ImportFromOtherLauncher {
        launcher: OtherLauncher,
        import_job: ImportFromOtherLauncherJob,
        modal_action: ModalAction,
    },
    GetAccountSkin {
        account: Uuid,
        result: tokio::sync::oneshot::Sender<AccountSkinResult>
    },
    SetAccountSkin {
        account: Uuid,
        skin: UniqueBytes,
        variant: SkinVariant,
    },
    GetAccountCapes {
        account: Uuid,
        result: tokio::sync::oneshot::Sender<AccountCapesResult>,
    },
    SetAccountCape {
        account: Uuid,
        cape: Option<Uuid>,
    },
    RequestSkinLibrary,
    RemoveFromSkinLibrary{
        skin: UniqueBytes,
    },
    AddToSkinLibrary {
        source: UrlOrFile,
    },
    CopyPlayerSkin {
        username: Arc<str>,
    },
    Login {
        account: Uuid,
        modal_action: ModalAction,
    },
    Quit,
    MoveInstanceToGroup {
        instance_id: InstanceID,
        group: Arc<str>
    },
}

#[derive(Debug)]
pub enum MessageToFrontend {
    CompetitivePreferences {
        saved: schema::backend_config::CompetitiveConfig,
        requested: Option<schema::backend_config::CompetitiveConfig>,
    },
    JavaLaunchDefaults {
        manual_workers: bool,
        manual_heap: bool,
        manual_gc: bool,
        reduced_count: Option<usize>,
    },
    GameplayActivity {
        session: Option<DownloadSession>,
        quiet_launcher: bool,
        defer_network: bool,
    },
    InstanceAdded {
        id: InstanceID,
        name: Ustr,
        icon: Option<UniqueBytes>,
        root_path: Arc<Path>,
        dot_minecraft_folder: Arc<Path>,
        configuration: InstanceConfiguration,
        playtime: InstancePlaytime,
        worlds_state: BridgeDataLoadState,
        servers_state: BridgeDataLoadState,
        content_states: enum_map::EnumMap<ContentFolder, BridgeDataLoadState>,
    },
    InstanceRemoved {
        id: InstanceID,
    },
    InstanceModified {
        id: InstanceID,
        name: Ustr,
        icon: Option<UniqueBytes>,
        root_path: Arc<Path>,
        dot_minecraft_folder: Arc<Path>,
        configuration: InstanceConfiguration,
        playtime: InstancePlaytime,
        status: InstanceStatus,
    },
    InstancePlaytimeUpdated {
        id: InstanceID,
        playtime: InstancePlaytime,
    },
    InstanceWorldsUpdated {
        id: InstanceID,
        worlds: Arc<[InstanceWorldSummary]>,
    },
    InstanceServersUpdated {
        id: InstanceID,
        servers: Arc<[InstanceServerSummary]>,
    },
    InstanceContentUpdated {
        id: InstanceID,
        content_folder: ContentFolder,
        content: Arc<[InstanceContentSummary]>,
    },
    AddNotification {
        notification_type: BridgeNotificationType,
        message: Arc<str>,
    },
    PlayReadinessNotice(PlayReadinessNotice),
    InstanceCrashed {
        id: InstanceID,
        instance_name: Arc<str>,
        exit_code: Option<i32>,
        diagnosis: CrashDiagnosisSummary,
    },
    AccountsUpdated {
        accounts: Arc<[Account]>,
        selected_account: Option<Uuid>,
    },
    Refresh,
    Quit,
    MoveInstanceToTop {
        id: InstanceID,
    },
    MetadataResult {
        request: MetadataRequest,
        result: Result<MetadataResult, Arc<str>>,
        keep_alive_handle: Option<KeepAliveNotifySignalHandle>,
    },
    SkinLibraryUpdated {
        skin_library: SkinLibrary,
    },
    RestartForUpdate,
    UpdateAvailable {
        update: UpdatePrompt,
    },
    OpenOrFocusMainWindow,
    ManualCurseforgeDownloadsRequired {
        request: ManualCurseforgeDownloadRequest,
    },
}

#[derive(Debug, Default)]
pub struct LogFiles {
    pub paths: Vec<Arc<Path>>,
    pub total_gzipped_size: usize,
}

#[derive(Debug)]
pub struct SyncTargetState {
    pub enabled: bool,
    pub is_file: bool,
    pub sync_count: usize,
    pub cannot_sync_count: usize,
    pub cannot_sync_instances: Vec<Arc<str>>,
}

#[derive(Debug)]
pub struct SyncGroupState {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub join_new: bool,
    /// Names of the instances in the group.
    pub members: Vec<Arc<str>>,
    pub targets: BTreeMap<Arc<str>, SyncTargetState>,
    /// Where the group's shared copy lives.
    pub folder: Arc<Path>,
}

#[derive(Debug)]
pub struct SyncInstanceState {
    pub id: InstanceID,
    pub name: Arc<str>,
    /// The group the instance is in, if any.
    pub group: Option<Arc<str>>,
}

#[derive(Debug)]
pub struct SyncState {
    pub sync_folder: Arc<Path>,
    pub groups: Vec<SyncGroupState>,
    pub instances: Vec<SyncInstanceState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeNotificationType {
    InstallerRequired,
    Updated,
    Success,
    Info,
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct BridgeDataLoadState(Arc<AtomicU8>);

impl Default for BridgeDataLoadState {
    fn default() -> Self {
        Self(Arc::new(AtomicU8::new(BridgeDataLoadState::UNLOADED)))
    }
}

impl BridgeDataLoadState {
    const LOADING: u8 = 1;
    const OBSERVED: u8 = 2;
    const DIRTY: u8 = 4;
    const UNLOADED: u8 = !Self::LOADING;

    pub fn should_load(&self) -> bool {
        // Must be observed and dirty, but not loading
        let value = self.0.load(std::sync::atomic::Ordering::Acquire);
        (value == Self::OBSERVED | Self::DIRTY) || (value == Self::UNLOADED)
    }

    pub fn is_not_unloaded(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire) != Self::UNLOADED
    }

    pub fn set_observed(&self) {
        self.0.fetch_or(Self::OBSERVED, std::sync::atomic::Ordering::AcqRel);
    }

    pub fn set_dirty(&self) {
        self.0.fetch_or(Self::DIRTY, std::sync::atomic::Ordering::AcqRel);
    }

    pub fn load_started(&self) {
        self.0.store(Self::LOADING, std::sync::atomic::Ordering::Release);
    }

    pub fn load_finished(&self) {
        self.0.fetch_and(!Self::LOADING, std::sync::atomic::Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickPlayLaunch {
    Singleplayer(OsString),
    Multiplayer(OsString),
    Realms(OsString),
}

impl QuickPlayLaunch {
    pub fn is_multiplayer(&self) -> bool {
        matches!(self, Self::Multiplayer(_) | Self::Realms(_))
    }
}

#[derive(Debug, Clone)]
pub enum EmbeddedOrRaw {
    Embedded(Arc<str>),
    Raw(UniqueBytes),
}

#[derive(Debug, Clone)]
pub enum AccountSkinResult {
    Success {
        skin: Option<UniqueBytes>,
        variant: SkinVariant,
    },
    NeedsLogin,
    UnableToLoadSkin,
}

#[derive(Debug, Clone)]
pub enum AccountCapesResult {
    Success {
        capes: Vec<MinecraftProfileCape>,
    },
    NeedsLogin,
}

#[derive(Clone, Debug)]
pub struct SkinLibrary {
    pub state: BridgeDataLoadState,
    pub skins: Arc<[UniqueBytes]>,
    pub folder: Arc<Path>
}

pub enum UrlOrFile {
    Url {
        url: Arc<str>,
    },
    File {
        path: PathBuf,
    }
}

#[derive(Clone)]
pub struct GameOutputMsg {
    pub time: i64,
    pub level: GameOutputLogLevel,
    pub text: Arc<[Arc<str>]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuroraProduct {
    Client,
    Ephemera,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuroraConflictResolution {
    /// Safely disable conflicting mods (`.disabled`) before installing.
    DisableConflicts,
    /// Leave conflicting renderer mods enabled and install anyway (duplicate same-product JARs are still disabled).
    KeepConflicts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuroraInstalledMod {
    pub version: Arc<str>,
    pub file_name: Arc<str>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuroraModConflict {
    pub file_name: Arc<str>,
    pub mod_id: Arc<str>,
    pub display_name: Arc<str>,
    pub reason: Arc<str>,
    pub is_renderer_conflict: bool,
    pub is_declared_break: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuroraRollbackInfo {
    pub product: AuroraProduct,
    pub previous_version: Arc<str>,
    pub updated_to_version: Arc<str>,
    pub previous_pinned_loader: Option<Arc<str>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuroraInstanceStatus {
    pub is_fabric: bool,
    pub client_installed: Option<AuroraInstalledMod>,
    pub ephemera_installed: Option<AuroraInstalledMod>,
    /// Stored rollback backup for Aurora Client, if an update replaced an earlier JAR.
    pub client_rollback: Option<AuroraRollbackInfo>,
    /// Stored rollback backup for Ephemera, if an update replaced an earlier JAR.
    pub ephemera_rollback: Option<AuroraRollbackInfo>,
    /// Enabled renderer mods (`sodium`, `iris`, `vulkanmod`, `nvidium`) currently present in `mods/`.
    pub renderer_conflicts: Vec<AuroraModConflict>,
    /// Active Ephemera conflicts (populated only when Ephemera is currently enabled).
    pub active_ephemera_conflicts: Vec<AuroraModConflict>,
    /// Active Aurora Client `breaks` conflicts (populated only when Aurora Client is currently enabled).
    pub active_client_breaks: Vec<AuroraModConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuroraUpdateReview {
    pub product: AuroraProduct,
    pub content_id: InstanceContentID,
    pub current_version: Arc<str>,
    pub new_version: Arc<str>,
    pub notes: Arc<str>,
    pub sha256: Arc<str>,
    pub size_bytes: u64,
    pub fabric_loader_upgrade: Option<(Arc<str>, Arc<str>)>,
    pub conflicts: Vec<AuroraModConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuroraAddPreview {
    pub product: AuroraProduct,
    pub version: Arc<str>,
    /// Conflicts with currently enabled mods (renderer conflicts and declared `breaks`).
    pub conflicts: Vec<AuroraModConflict>,
    pub will_install_fabric_api: bool,
    pub fabric_loader_upgrade: Option<(Arc<str>, Arc<str>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayReadinessAction {
    SignIn,
    ChooseAccount,
    OpenMods {
        instance_name: Arc<str>,
    },
    OpenSettings {
        instance_name: Arc<str>,
    },
    OpenWorlds {
        instance_name: Arc<str>,
    },
    PlayOffline {
        id: InstanceID,
        instance_name: Arc<str>,
        quick_play: Option<QuickPlayLaunch>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayReadinessNotice {
    pub title: Arc<str>,
    pub message: Arc<str>,
    pub is_blocker: bool,
    pub action: Option<PlayReadinessAction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayReadinessResult {
    pub ready: bool,
    pub notices: Vec<PlayReadinessNotice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashDiagnosisAction {
    OpenMods,
    OpenSettings,
    OpenConfigFolder,
    OpenLogs,
    StartModBisect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashDiagnosisSummary {
    pub category: Arc<str>,
    pub title: Arc<str>,
    pub message: Arc<str>,
    pub is_known_cause: bool,
    pub implicated_mod_ids: Vec<Arc<str>>,
    pub suggested_action: Option<CrashDiagnosisAction>,
    pub crash_report_path: Option<Arc<Path>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BisectStatusKind {
    InProgress,
    FoundCulprit,
    NoCulpritFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BisectState {
    pub status: BisectStatusKind,
    pub step: u32,
    pub estimated_total_steps: u32,
    pub remaining_suspects: usize,
    pub active_test_count: usize,
    pub can_undo: bool,
    pub culprit_file: Option<Arc<str>>,
    pub culprit_name: Option<Arc<str>>,
    pub active_test_names: Vec<Arc<str>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherShortcutLocation {
    Desktop,
    StartMenu,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldBackupSummary {
    pub id: Arc<str>,
    pub world_directory: Arc<str>,
    pub created_at_ms: u64,
    pub size_bytes: u64,
    pub label: Option<Arc<str>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceStorageEntry {
    pub name: Arc<str>,
    pub total_bytes: u64,
    pub mods_bytes: u64,
    pub saves_bytes: u64,
    pub backups_bytes: u64,
    pub logs_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeStorageEntry {
    pub name: Arc<str>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageOverview {
    pub total_bytes: u64,
    pub instances_bytes: u64,
    pub shared_game_bytes: u64,
    pub runtimes_bytes: u64,
    pub metadata_cache_bytes: u64,
    pub aurora_jar_cache_bytes: u64,
    pub temp_bytes: u64,
    pub other_bytes: u64,
    pub instances: Vec<InstanceStorageEntry>,
    pub runtimes: Vec<RuntimeStorageEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoragePruneOptions {
    pub prune_temp: bool,
    pub prune_metadata_cache: bool,
    pub prune_aurora_jar_cache: bool,
    pub remove_runtimes: Vec<Arc<str>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoragePruneReport {
    pub reclaimed_bytes: u64,
    pub removed_files: usize,
    pub removed_runtimes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceRecoveryReport {
    pub instance_name: Arc<str>,
    pub total_bytes: u64,
    pub corrupt_mod_jars: Vec<Arc<str>>,
    pub stale_temp_entries: usize,
    pub warnings: Vec<Arc<str>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryCleanupReport {
    pub removed_temp_entries: usize,
    pub removed_corrupt_cache_files: usize,
    pub cleared_metadata_cache: bool,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCenterProductPlan {
    pub product: AuroraProduct,
    pub content_id: InstanceContentID,
    pub current_version: Arc<str>,
    /// `None` when the installed version is already the newest compatible release.
    pub target_version: Option<Arc<str>>,
    pub sha256: Option<Arc<str>>,
    pub size_bytes: Option<u64>,
    pub fabric_loader_upgrade: Option<(Arc<str>, Arc<str>)>,
    pub conflicts: Vec<AuroraModConflict>,
    pub error: Option<Arc<str>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCenterStatus {
    UpToDate,
    Pending,
    /// Pending, but not applicable right now (the reason is shown).
    Blocked(Arc<str>),
    CheckFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCenterInstancePlan {
    pub id: InstanceID,
    pub name: Arc<str>,
    pub minecraft_version: Arc<str>,
    pub status: UpdateCenterStatus,
    pub products: Vec<UpdateCenterProductPlan>,
    /// Enabled renderer mods (Sodium, Iris, VulkanMod, Nvidium) in the instance.
    pub renderer_conflicts: Vec<AuroraModConflict>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateCenterPlan {
    /// Instances with Aurora Client or Ephemera installed, actionable ones first.
    pub instances: Vec<UpdateCenterInstancePlan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCenterApplyResult {
    pub id: InstanceID,
    pub instance_name: Arc<str>,
    pub product: AuroraProduct,
    /// A success message, or why the update failed (the instance is left as it was).
    pub result: Result<Arc<str>, Arc<str>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestorePointReason {
    Manual,
    BeforeAuroraUpdate,
    BeforeModBisect,
    BeforeRestore,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestorePointDiff {
    /// Files a restore adds back.
    pub added: Vec<Arc<str>>,
    /// Files a restore removes.
    pub removed: Vec<Arc<str>>,
    /// Files a restore replaces.
    pub changed: Vec<Arc<str>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePointSummary {
    pub id: Arc<str>,
    pub created_at_ms: u64,
    pub reason: RestorePointReason,
    pub label: Option<Arc<str>>,
    pub file_count: usize,
    pub total_bytes: u64,
    /// The change from the previous restore point; `None` for the oldest.
    pub delta_from_previous: Option<RestorePointDiff>,
    /// Folders that were shared through a sync group and are never restored.
    pub skipped_trees: Vec<Arc<str>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePointRestored {
    pub restored: RestorePointSummary,
    pub safety_point: Option<RestorePointSummary>,
    pub diff: RestorePointDiff,
}

/// One side of an A/B benchmark. `None` keeps the instance's own setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BenchmarkVariant {
    pub ephemera_enabled: Option<bool>,
    pub performance_mode: Option<PerformanceMode>,
    pub reduce_java_workers: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkRequest {
    pub config_a: BenchmarkVariant,
    pub config_b: BenchmarkVariant,
    /// Seconds measured after the game has had `load_seconds` to load the target.
    pub run_seconds: u32,
    pub load_seconds: u32,
    pub quick_play: Option<QuickPlayLaunch>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkMetrics {
    pub avg_fps: f64,
    pub one_percent_low_fps: f64,
    pub p99_frame_ms: f64,
    pub gc_pause_ms: Option<f64>,
    pub from_game_log: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BenchmarkMetricDelta {
    pub a: f64,
    pub b: f64,
    /// B's change relative to A, in percent.
    pub percent: f64,
    pub higher_is_better: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkComparison {
    pub id: Arc<str>,
    pub instance_name: Arc<str>,
    pub created_at_ms: u64,
    pub run_seconds: u32,
    pub target: Option<Arc<str>>,
    pub label_a: Arc<str>,
    pub label_b: Arc<str>,
    pub metrics_a: BenchmarkMetrics,
    pub metrics_b: BenchmarkMetrics,
    pub avg_fps: BenchmarkMetricDelta,
    pub one_percent_low_fps: BenchmarkMetricDelta,
    pub p99_frame_ms: BenchmarkMetricDelta,
    pub gc_pause_ms: Option<BenchmarkMetricDelta>,
}
