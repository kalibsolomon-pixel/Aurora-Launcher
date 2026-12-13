use std::{collections::BTreeSet, sync::Arc};

use enumset::{EnumSet, EnumSetType};
use serde::{Deserialize, Serialize};

use crate::instance::{
    InstanceJvmBinaryConfiguration, InstanceJvmFlagsConfiguration, InstanceMemoryConfiguration,
    is_default_jvm_binary_configuration, is_default_jvm_flags_configuration, is_default_memory_configuration,
};

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct BackendConfig {
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub competitive: CompetitiveConfig,
    /// Pandora's single set of synced files and folders, shared by every instance. Read only to migrate it into the
    /// "All instances" sync group; see [`BackendConfig::migrate_sync_targets`].
    #[serde(default, skip_serializing_if = "is_default_sync_targets", deserialize_with = "try_deserialize_sync_targets")]
    pub sync_targets: SyncTargets,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::try_deserialize")]
    pub sync_groups: Vec<SyncGroup>,
    #[serde(default, skip_serializing_if = "crate::skip_if_default", deserialize_with = "crate::try_deserialize")]
    pub proxy: ProxyConfig,
    #[serde(default, deserialize_with = "crate::try_deserialize", skip_serializing_if = "is_default_memory_configuration")]
    pub memory: Option<InstanceMemoryConfiguration>,
    #[serde(default, deserialize_with = "crate::try_deserialize", skip_serializing_if = "is_default_jvm_flags_configuration")]
    pub jvm_flags: Option<InstanceJvmFlagsConfiguration>,
    #[serde(default, deserialize_with = "crate::try_deserialize", skip_serializing_if = "is_default_jvm_binary_configuration")]
    pub jvm_binary: Option<InstanceJvmBinaryConfiguration>,
    #[serde(default, deserialize_with = "crate::try_deserialize", skip_serializing_if = "is_default_discord_rpc")]
    pub discord_rpc: DiscordRichPresenceConfig,
}

/// Preferences survive turning the mode off. Existing installations remain opted out.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(default)]
pub struct CompetitiveConfig {
    pub enabled: bool,
    pub multiplayer_quick_play_only: bool,
    pub quiet_launcher: bool,
    pub skip_live_output: bool,
    pub defer_network: bool,
    pub prioritize_game: bool,
    pub download_limit: DownloadLimit,
}

impl Default for CompetitiveConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            multiplayer_quick_play_only: false,
            quiet_launcher: true,
            skip_live_output: false,
            defer_network: true,
            prioritize_game: false,
            download_limit: DownloadLimit::default(),
        }
    }
}

impl CompetitiveConfig {
    /// Only change launcher activity and bandwidth. Keep the user's launch scope,
    /// live output and Windows process priority choices.
    pub fn match_preset(self) -> Self {
        Self {
            enabled: true,
            quiet_launcher: true,
            defer_network: true,
            download_limit: DownloadLimit::AfterPlay,
            ..self
        }
    }

    pub fn applies_to(self, multiplayer_quick_play: bool) -> bool {
        self.enabled && (!self.multiplayer_quick_play_only || multiplayer_quick_play)
    }

    pub fn suppress_live_output(self, multiplayer_quick_play: bool) -> bool {
        self.applies_to(multiplayer_quick_play) && self.skip_live_output
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum DownloadLimit {
    Unlimited,
    /// Wait before opening another file. Existing transfers share the lowest available rate.
    AfterPlay,
    Kbps250,
    Kbps500,
    #[default]
    Mbps1,
    Mbps2,
    Mbps5,
    Mbps10,
}

impl DownloadLimit {
    pub fn kbps(self) -> Option<std::num::NonZeroU32> {
        use std::num::NonZeroU32;
        match self {
            Self::Unlimited => None,
            Self::AfterPlay | Self::Kbps250 => NonZeroU32::new(250),
            Self::Kbps500 => NonZeroU32::new(500),
            Self::Mbps1 => NonZeroU32::new(1_000),
            Self::Mbps2 => NonZeroU32::new(2_000),
            Self::Mbps5 => NonZeroU32::new(5_000),
            Self::Mbps10 => NonZeroU32::new(10_000),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct DiscordRichPresenceConfig {
    #[serde(default, deserialize_with = "crate::try_deserialize")]
    pub enabled: bool,
    #[serde(default = "crate::default_true", deserialize_with = "crate::try_deserialize")]
    pub show_instance_name: bool,
    #[serde(default = "crate::default_true", deserialize_with = "crate::try_deserialize")]
    pub show_version: bool,
    #[serde(default = "crate::default_true", deserialize_with = "crate::try_deserialize")]
    pub show_loader: bool,
    #[serde(default = "crate::default_true", deserialize_with = "crate::try_deserialize")]
    pub show_elapsed_time: bool,
}

impl Default for DiscordRichPresenceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            show_instance_name: true,
            show_version: true,
            show_loader: true,
            show_elapsed_time: true,
        }
    }
}

fn is_default_discord_rpc(cfg: &DiscordRichPresenceConfig) -> bool {
    *cfg == DiscordRichPresenceConfig::default()
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    #[serde(default, skip_serializing_if = "crate::skip_if_default", deserialize_with = "crate::try_deserialize")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "crate::skip_if_default", deserialize_with = "crate::try_deserialize")]
    pub protocol: ProxyProtocol,
    #[serde(default, skip_serializing_if = "crate::skip_if_default", deserialize_with = "crate::try_deserialize")]
    pub host: String,
    #[serde(default, skip_serializing_if = "crate::skip_if_default", deserialize_with = "crate::try_deserialize")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "crate::skip_if_default", deserialize_with = "crate::try_deserialize")]
    pub auth_enabled: bool,
    #[serde(default, skip_serializing_if = "crate::skip_if_default", deserialize_with = "crate::try_deserialize")]
    pub username: String,
}

impl ProxyConfig {
    pub fn to_url(&self, password: Option<&str>) -> Option<String> {
        if !self.enabled || self.host.is_empty() {
            return None;
        }

        let scheme = self.protocol.scheme();

        if self.auth_enabled && !self.username.is_empty() {
            let password = password.unwrap_or("");
            // URL-encode username and password to handle special characters
            let username = urlencoding::encode(&self.username);
            let password = urlencoding::encode(password);
            Some(format!("{}://{}:{}@{}:{}", scheme, username, password, self.host, self.port))
        } else {
            Some(format!("{}://{}:{}", scheme, self.host, self.port))
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum ProxyProtocol {
    #[default]
    Http,
    Https,
    Socks5,
}

impl ProxyProtocol {
    pub fn scheme(&self) -> &'static str {
        match self {
            ProxyProtocol::Http => "http",
            ProxyProtocol::Https => "https",
            ProxyProtocol::Socks5 => "socks5",
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            ProxyProtocol::Http => "HTTP",
            ProxyProtocol::Https => "HTTPS",
            ProxyProtocol::Socks5 => "SOCKS5",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "HTTP" => ProxyProtocol::Http,
            "HTTPS" => ProxyProtocol::Https,
            "SOCKS5" => ProxyProtocol::Socks5,
            _ => ProxyProtocol::Http,
        }
    }
}

/// The id of the sync group made from Pandora's single set of sync targets. Its shared store is the root of the
/// synced folder, where those targets already live.
pub const DEFAULT_SYNC_GROUP: &str = "default";

/// Instances that share some of their files and folders. Folders are linked to the group's own shared copy; files
/// are copied from whichever member changed them last when an instance starts.
#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct SyncGroup {
    pub id: Arc<str>,
    pub name: Arc<str>,
    /// Whether instances that were never assigned a group, including new ones, belong to this group. At most one
    /// group has it.
    #[serde(default, deserialize_with = "crate::try_deserialize")]
    pub join_new: bool,
    #[serde(default, deserialize_with = "crate::try_deserialize")]
    pub files: BTreeSet<Arc<str>>,
    #[serde(default, deserialize_with = "crate::try_deserialize")]
    pub folders: BTreeSet<Arc<str>>,
}

impl BackendConfig {
    /// Turns Pandora's shared sync targets into the "All instances" group, which unassigned and new instances join,
    /// so existing syncing keeps working. Returns whether anything changed. With no groups at all, the same group is
    /// created empty, so there is always a place to start.
    pub fn migrate_sync_targets(&mut self, all_instances_name: &str) -> bool {
        if !self.sync_groups.is_empty() {
            return false;
        }
        let targets = std::mem::take(&mut self.sync_targets);
        self.sync_groups.push(SyncGroup {
            id: DEFAULT_SYNC_GROUP.into(),
            name: all_instances_name.into(),
            join_new: true,
            files: targets.files,
            folders: targets.folders,
        });
        true
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct SyncTargets {
    pub files: BTreeSet<Arc<str>>,
    pub folders: BTreeSet<Arc<str>>,
}

fn is_default_sync_targets(sync_targets: &SyncTargets) -> bool {
    sync_targets.files.is_empty() && sync_targets.folders.is_empty()
}

fn try_deserialize_sync_targets<'de, D>(deserializer: D) -> Result<SyncTargets, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;

    // Migration from previous bitset
    if let serde_json::Value::Number(_) = value {
        let Ok(legacy) = EnumSet::<LegacySyncTarget>::deserialize(value) else {
            return Ok(SyncTargets::default());
        };

        let mut targets = SyncTargets::default();
        for legacy_target in legacy {
            let (name, file) = legacy_target.get_new_target();
            if file {
                targets.files.insert(name.into());
            } else {
                targets.folders.insert(name.into());
            }
        }
        return Ok(targets);
    }

    Ok(SyncTargets::deserialize(value).unwrap_or_default())
}

#[derive(Debug, enum_map::Enum, EnumSetType, strum::EnumIter)]
enum LegacySyncTarget {
    Options = 0,
    Servers = 1,
    Commands = 2,
    Hotbars = 13,
    Saves = 3,
    Config = 4,
    Screenshots = 5,
    Resourcepacks = 6,
    Shaderpacks = 7,
    Flashback = 8,
    DistantHorizons = 9,
    Voxy = 10,
    XaerosMinimap = 11,
    Bobby = 12,
    Litematic = 14,
}

impl LegacySyncTarget {
    pub fn get_new_target(self) -> (&'static str, bool) {
        match self {
            LegacySyncTarget::Options => ("options.txt", true),
            LegacySyncTarget::Servers => ("servers.dat", true),
            LegacySyncTarget::Commands => ("command_history.txt", true),
            LegacySyncTarget::Hotbars => ("hotbar.nbt", true),
            LegacySyncTarget::Saves => ("saves", false),
            LegacySyncTarget::Config => ("config", false),
            LegacySyncTarget::Screenshots => ("screenshots", false),
            LegacySyncTarget::Resourcepacks => ("resourcepacks", false),
            LegacySyncTarget::Shaderpacks => ("shaderpacks", false),
            LegacySyncTarget::Flashback => ("flashback", false),
            LegacySyncTarget::DistantHorizons => ("Distant_Horizons_server_data", false),
            LegacySyncTarget::Voxy => (".voxy", false),
            LegacySyncTarget::XaerosMinimap => ("xaero", false),
            LegacySyncTarget::Bobby => (".bobby", false),
            LegacySyncTarget::Litematic => ("schematics", false),
        }
    }
}

#[cfg(test)]
mod sync_group_tests {
    use super::*;

    #[test]
    fn live_output_stays_available_until_explicitly_disabled_for_competitive_play() {
        let mut config: CompetitiveConfig = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert!(!config.suppress_live_output(false));
        config.skip_live_output = true;
        assert!(config.suppress_live_output(false));
        assert!(config.suppress_live_output(true));
        config.multiplayer_quick_play_only = true;
        assert!(!config.suppress_live_output(false));
        assert!(config.suppress_live_output(true));
        config.enabled = false;
        let saved = serde_json::to_string(&config).unwrap();
        let restored: CompetitiveConfig = serde_json::from_str(&saved).unwrap();
        assert!(restored.skip_live_output);
        assert!(restored.multiplayer_quick_play_only);
        assert!(!restored.suppress_live_output(true));
    }

    #[test]
    fn competitive_settings_are_opt_in_and_survive_disabling() {
        let mut config: BackendConfig = serde_json::from_str("{}").unwrap();
        assert!(!config.competitive.enabled);
        assert!(!config.competitive.match_preset().prioritize_game);
        assert!(serde_json::to_value(&config).unwrap().get("competitive").is_none());
        config.competitive.download_limit = DownloadLimit::Mbps5;
        config.competitive.prioritize_game = true;
        let saved = serde_json::to_value(&config).unwrap();
        let restored: BackendConfig = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.competitive, config.competitive);
        let malformed: BackendConfig =
            serde_json::from_str(r#"{"competitive":{"enabled":true,"download_limit":"invalid"}}"#).unwrap();
        assert!(!malformed.competitive.enabled);
    }

    #[test]
    fn pandora_sync_targets_become_the_all_instances_group() {
        let mut config: BackendConfig =
            serde_json::from_str(r#"{"sync_targets":{"files":["options.txt"],"folders":["saves"]}}"#).unwrap();
        assert!(config.migrate_sync_targets("All instances"));
        assert_eq!(config.sync_groups.len(), 1);
        let group = &config.sync_groups[0];
        assert_eq!((&*group.id, &*group.name, group.join_new), (DEFAULT_SYNC_GROUP, "All instances", true));
        assert!(group.files.contains("options.txt") && group.folders.contains("saves"));
        assert!(config.sync_targets.files.is_empty() && config.sync_targets.folders.is_empty());
        // Groups are migrated once.
        assert!(!config.migrate_sync_targets("All instances"));

        let saved = serde_json::to_value(&config).unwrap();
        assert!(saved.get("sync_targets").is_none());
        let reloaded: BackendConfig = serde_json::from_value(saved).unwrap();
        assert_eq!(reloaded.sync_groups, config.sync_groups);
    }
}
