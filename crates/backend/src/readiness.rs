//! Pre-launch play readiness checks for an instance.
//!
//! Collects local instance, account, custom Java, memory, quick-play and Fabric mod-conflict state without doing any
//! network I/O or mutating files, then delegates rule evaluation to `aurora::readiness`.

use std::{path::Path, sync::Arc};

use aurora::readiness::{
    self, AccountReadiness, CustomJavaReadiness, MemoryReadiness, QuickPlayKind, ReadinessAction, ReadinessInput,
    ReadinessSeverity,
};
use bridge::{
    instance::InstanceID,
    message::{PlayReadinessAction, PlayReadinessNotice, PlayReadinessResult, QuickPlayLaunch},
};
use schema::{
    instance::{InstanceJvmBinaryConfiguration, InstanceMemoryConfiguration},
    loader::Loader,
};
use uuid::Uuid;

use crate::{BackendState, account::BackendAccountInfo};

impl BackendState {
    /// Checks whether `id` is ready to play right now, returning any blockers and non-blocking quick-play advisories.
    pub fn check_play_readiness(&self, id: InstanceID, quick_play: Option<QuickPlayLaunch>) -> PlayReadinessResult {
        let (instance_name, dot_minecraft, already_launching, mut configuration) = {
            let mut instance_state = self.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                return PlayReadinessResult {
                    ready: false,
                    notices: vec![PlayReadinessNotice {
                        title: "Instance not found".into(),
                        message: "This instance no longer exists.".into(),
                        is_blocker: true,
                        action: None,
                    }],
                };
            };
            let already_launching = instance.launch_keepalive.as_ref().is_some_and(|keepalive| keepalive.is_alive());
            (
                instance.name.to_string(),
                instance.dot_minecraft_path.clone(),
                already_launching,
                instance.configuration.get().clone(),
            )
        };

        crate::launch::apply_global_launch_defaults(&mut configuration, self.config.lock().get());

        let account = {
            let mut account_info = self.account_info.write();
            evaluate_account_readiness(account_info.get(), configuration.preferred_account)
        };
        let custom_java = evaluate_custom_java_readiness(configuration.jvm_binary.as_ref());
        let memory = evaluate_memory_readiness(configuration.memory.as_ref());
        let quick_play_kind = quick_play.as_ref().map(|qp| evaluate_quick_play_kind(&dot_minecraft, qp));

        let (active_ephemera_conflicts, active_client_breaks) = if configuration.loader == Loader::Fabric {
            let scanned = aurora::conflicts::scan_mods_dir(&dot_minecraft.join("mods"));
            aurora::conflicts::find_active_conflicts(&scanned)
        } else {
            (Vec::new(), Vec::new())
        };

        let input = ReadinessInput {
            instance_name: instance_name.clone(),
            minecraft_version: configuration.minecraft_version.as_str().to_owned(),
            already_launching,
            account,
            custom_java,
            memory,
            quick_play: quick_play_kind,
            active_ephemera_conflicts,
            active_client_breaks,
        };

        let issues = readiness::evaluate(&input);
        let ready = !issues.iter().any(|issue| issue.severity == ReadinessSeverity::Blocker);
        let instance_name: Arc<str> = Arc::from(instance_name.as_str());
        let notices = issues
            .into_iter()
            .map(|issue| PlayReadinessNotice {
                title: Arc::from(issue.title.as_str()),
                message: Arc::from(issue.message.as_str()),
                is_blocker: issue.severity == ReadinessSeverity::Blocker,
                action: issue.action.map(|action| map_action(action, &instance_name)),
            })
            .collect();

        PlayReadinessResult { ready, notices }
    }
}

fn map_action(action: ReadinessAction, instance_name: &Arc<str>) -> PlayReadinessAction {
    match action {
        ReadinessAction::SignIn => PlayReadinessAction::SignIn,
        ReadinessAction::ChooseAccount => PlayReadinessAction::ChooseAccount,
        ReadinessAction::OpenMods => PlayReadinessAction::OpenMods {
            instance_name: instance_name.clone(),
        },
        ReadinessAction::OpenSettings => PlayReadinessAction::OpenSettings {
            instance_name: instance_name.clone(),
        },
        ReadinessAction::OpenWorlds => PlayReadinessAction::OpenWorlds {
            instance_name: instance_name.clone(),
        },
    }
}

fn evaluate_account_readiness(account_info: &BackendAccountInfo, preferred_account: Option<Uuid>) -> AccountReadiness {
    if account_info.accounts.is_empty() {
        return AccountReadiness::NoAccounts;
    }
    if let Some(uuid) = preferred_account {
        return match account_info.accounts.get(&uuid) {
            Some(account) if account.offline => AccountReadiness::ReadyOffline {
                username: account.username.to_string(),
            },
            Some(account) => AccountReadiness::ReadyMicrosoft {
                username: account.username.to_string(),
            },
            None => AccountReadiness::OverrideMissing,
        };
    }
    match account_info.selected_account.and_then(|uuid| account_info.accounts.get(&uuid)) {
        Some(account) if account.offline => AccountReadiness::ReadyOffline {
            username: account.username.to_string(),
        },
        Some(account) => AccountReadiness::ReadyMicrosoft {
            username: account.username.to_string(),
        },
        None => AccountReadiness::NoneSelected,
    }
}

fn evaluate_custom_java_readiness(jvm_binary: Option<&InstanceJvmBinaryConfiguration>) -> CustomJavaReadiness {
    let Some(binary) = jvm_binary.filter(|binary| binary.enabled) else {
        return CustomJavaReadiness::Managed;
    };
    let Some(path) = binary.path.as_ref() else {
        return CustomJavaReadiness::MissingPath;
    };
    if path.is_file() {
        CustomJavaReadiness::Valid
    } else {
        CustomJavaReadiness::NotFound(path.display().to_string())
    }
}

fn evaluate_memory_readiness(memory: Option<&InstanceMemoryConfiguration>) -> MemoryReadiness {
    let Some(memory) = memory.filter(|memory| memory.enabled) else {
        return MemoryReadiness::Default;
    };
    if memory.max < 128 || (memory.min > 0 && memory.min > memory.max) {
        MemoryReadiness::Invalid {
            min: memory.min,
            max: memory.max,
        }
    } else {
        MemoryReadiness::Valid
    }
}

fn evaluate_quick_play_kind(dot_minecraft: &Path, quick_play: &QuickPlayLaunch) -> QuickPlayKind {
    match quick_play {
        QuickPlayLaunch::Singleplayer(folder) => {
            let world_exists = dot_minecraft.join("saves").join(folder).is_dir();
            QuickPlayKind::Singleplayer {
                world_name: folder.to_string_lossy().into_owned(),
                world_exists,
            }
        },
        QuickPlayLaunch::Multiplayer(address) => QuickPlayKind::Multiplayer {
            address: address.to_string_lossy().into_owned(),
        },
        QuickPlayLaunch::Realms(id) => QuickPlayKind::Realms {
            id: id.to_string_lossy().into_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::BackendAccount;

    #[test]
    fn account_readiness_distinguishes_empty_unselected_override_and_offline() {
        let mut info = BackendAccountInfo::default();
        assert_eq!(evaluate_account_readiness(&info, None), AccountReadiness::NoAccounts);

        let ms_id = Uuid::new_v4();
        let off_id = Uuid::new_v4();
        info.accounts.insert(
            ms_id,
            BackendAccount {
                username: "Player".into(),
                offline: false,
                head: None,
            },
        );
        info.accounts.insert(
            off_id,
            BackendAccount {
                username: "Local".into(),
                offline: true,
                head: None,
            },
        );

        assert_eq!(evaluate_account_readiness(&info, None), AccountReadiness::NoneSelected);
        assert_eq!(evaluate_account_readiness(&info, Some(Uuid::new_v4())), AccountReadiness::OverrideMissing);
        assert_eq!(
            evaluate_account_readiness(&info, Some(off_id)),
            AccountReadiness::ReadyOffline {
                username: "Local".into()
            }
        );

        info.selected_account = Some(ms_id);
        assert_eq!(
            evaluate_account_readiness(&info, None),
            AccountReadiness::ReadyMicrosoft {
                username: "Player".into()
            }
        );
    }

    #[test]
    fn memory_and_custom_java_checks_catch_invalid_settings() {
        assert_eq!(evaluate_memory_readiness(None), MemoryReadiness::Default);
        assert_eq!(
            evaluate_memory_readiness(Some(&InstanceMemoryConfiguration {
                enabled: false,
                min: 4096,
                max: 64
            })),
            MemoryReadiness::Default
        );
        assert_eq!(
            evaluate_memory_readiness(Some(&InstanceMemoryConfiguration {
                enabled: true,
                min: 4096,
                max: 2048
            })),
            MemoryReadiness::Invalid { min: 4096, max: 2048 }
        );
        assert_eq!(
            evaluate_memory_readiness(Some(&InstanceMemoryConfiguration {
                enabled: true,
                min: 512,
                max: 4096
            })),
            MemoryReadiness::Valid
        );

        assert_eq!(
            evaluate_custom_java_readiness(Some(&InstanceJvmBinaryConfiguration {
                enabled: true,
                path: None
            })),
            CustomJavaReadiness::MissingPath
        );
        assert!(matches!(
            evaluate_custom_java_readiness(Some(&InstanceJvmBinaryConfiguration {
                enabled: true,
                path: Some(Arc::from(Path::new("C:/does-not-exist/javaw.exe"))),
            })),
            CustomJavaReadiness::NotFound(_)
        ));
    }
}
