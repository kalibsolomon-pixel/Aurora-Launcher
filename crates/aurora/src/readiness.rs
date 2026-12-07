//! Pre-launch play readiness rules.
//!
//! Evaluates whether an instance is ready to play before launching, explaining every blocker or quick-play advisory
//! with a suggested one-click fix action.

use crate::conflicts::{ConflictKind, ModConflict};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessSeverity {
    /// Stops launch and tells the user how to fix the problem.
    Blocker,
    /// Informs the user without blocking launch.
    Advisory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessAction {
    SignIn,
    ChooseAccount,
    OpenMods,
    OpenSettings,
    OpenWorlds,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadinessIssue {
    pub code: &'static str,
    pub title: String,
    pub message: String,
    pub severity: ReadinessSeverity,
    pub action: Option<ReadinessAction>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountReadiness {
    ReadyMicrosoft { username: String },
    ReadyOffline { username: String },
    NoAccounts,
    NoneSelected,
    OverrideMissing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CustomJavaReadiness {
    Managed,
    Valid,
    MissingPath,
    NotFound(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryReadiness {
    Default,
    Valid,
    Invalid { min: u32, max: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickPlayKind {
    Singleplayer {
        world_name: String,
        world_exists: bool,
    },
    Multiplayer {
        address: String,
    },
    Realms {
        id: String,
    },
}

#[derive(Clone, Debug)]
pub struct ReadinessInput {
    pub instance_name: String,
    pub minecraft_version: String,
    pub already_launching: bool,
    pub account: AccountReadiness,
    pub custom_java: CustomJavaReadiness,
    pub memory: MemoryReadiness,
    pub quick_play: Option<QuickPlayKind>,
    pub active_ephemera_conflicts: Vec<ModConflict>,
    pub active_client_breaks: Vec<ModConflict>,
}

/// Evaluates an instance's readiness before launch, returning blockers and advisories in priority order.
pub fn evaluate(input: &ReadinessInput) -> Vec<ReadinessIssue> {
    let mut issues = Vec::new();

    if input.already_launching {
        issues.push(ReadinessIssue {
            code: "already_launching",
            title: "Already starting".into(),
            message: format!("{} is already starting.", input.instance_name),
            severity: ReadinessSeverity::Blocker,
            action: None,
        });
        return issues;
    }

    match &input.account {
        AccountReadiness::ReadyMicrosoft { .. } | AccountReadiness::ReadyOffline { .. } => {},
        AccountReadiness::NoAccounts => issues.push(ReadinessIssue {
            code: "no_accounts",
            title: "Sign in to play".into(),
            message: "No Minecraft account is signed in yet. Sign in with Microsoft or add an account.".into(),
            severity: ReadinessSeverity::Blocker,
            action: Some(ReadinessAction::SignIn),
        }),
        AccountReadiness::NoneSelected => issues.push(ReadinessIssue {
            code: "no_account_selected",
            title: "Choose an account".into(),
            message: "Select a Minecraft account before playing.".into(),
            severity: ReadinessSeverity::Blocker,
            action: Some(ReadinessAction::ChooseAccount),
        }),
        AccountReadiness::OverrideMissing => issues.push(ReadinessIssue {
            code: "account_override_missing",
            title: "Account not found".into(),
            message: format!(
                "The account chosen for {} was removed. Pick another account to play.",
                input.instance_name
            ),
            severity: ReadinessSeverity::Blocker,
            action: Some(ReadinessAction::ChooseAccount),
        }),
    }

    if let Some(quick_play) = &input.quick_play {
        match quick_play {
            QuickPlayKind::Singleplayer {
                world_name,
                world_exists: false,
            } => issues.push(ReadinessIssue {
                code: "quick_play_world_missing",
                title: "World not found".into(),
                message: format!("World '{world_name}' is no longer in {}'s saves folder.", input.instance_name),
                severity: ReadinessSeverity::Blocker,
                action: Some(ReadinessAction::OpenWorlds),
            }),
            QuickPlayKind::Realms { .. } if matches!(input.account, AccountReadiness::ReadyOffline { .. }) => {
                issues.push(ReadinessIssue {
                    code: "quick_play_realms_offline",
                    title: "Microsoft account required".into(),
                    message: "Minecraft Realms requires a signed-in Microsoft account.".into(),
                    severity: ReadinessSeverity::Blocker,
                    action: Some(ReadinessAction::ChooseAccount),
                });
            },
            _ => {},
        }
    }

    match &input.custom_java {
        CustomJavaReadiness::Managed | CustomJavaReadiness::Valid => {},
        CustomJavaReadiness::MissingPath => issues.push(ReadinessIssue {
            code: "custom_java_missing_path",
            title: "Custom Java not set".into(),
            message: format!(
                "Custom Java is enabled for {}, but no Java executable is selected.",
                input.instance_name
            ),
            severity: ReadinessSeverity::Blocker,
            action: Some(ReadinessAction::OpenSettings),
        }),
        CustomJavaReadiness::NotFound(path) => issues.push(ReadinessIssue {
            code: "custom_java_not_found",
            title: "Custom Java not found".into(),
            message: format!(
                "The selected Java executable ({path}) could not be found. Fix it in Settings or switch back to managed Java."
            ),
            severity: ReadinessSeverity::Blocker,
            action: Some(ReadinessAction::OpenSettings),
        }),
    }

    if let MemoryReadiness::Invalid { min, max } = input.memory {
        issues.push(ReadinessIssue {
            code: "invalid_memory",
            title: "Invalid memory settings".into(),
            message: format!(
                "Maximum memory ({max} MiB) must be at least 128 MiB and not smaller than minimum memory ({min} MiB)."
            ),
            severity: ReadinessSeverity::Blocker,
            action: Some(ReadinessAction::OpenSettings),
        });
    }

    if !input.active_ephemera_conflicts.is_empty() {
        let names = unique_names(&input.active_ephemera_conflicts);
        issues.push(ReadinessIssue {
            code: "ephemera_renderer_conflict",
            title: if input
                .active_ephemera_conflicts
                .iter()
                .all(|conflict| conflict.kind == ConflictKind::RendererConflict)
            {
                "Renderer conflict".into()
            } else {
                "Ephemera conflict".into()
            },
            message: format!("Ephemera conflicts with {names}. Resolve the conflict before playing."),
            severity: ReadinessSeverity::Blocker,
            action: Some(ReadinessAction::OpenMods),
        });
    }

    if !input.active_client_breaks.is_empty() {
        let names = unique_names(&input.active_client_breaks);
        issues.push(ReadinessIssue {
            code: "aurora_client_break",
            title: "Incompatible mod".into(),
            message: format!("Aurora Client conflicts with {names}. Review the conflicting mods before playing."),
            severity: ReadinessSeverity::Blocker,
            action: Some(ReadinessAction::OpenMods),
        });
    }

    // Non-blocking quick-play advisories only matter when launch will actually proceed.
    if !issues.iter().any(|issue| issue.severity == ReadinessSeverity::Blocker)
        && let Some(quick_play) = &input.quick_play
    {
        if !supports_quick_play(&input.minecraft_version) {
            issues.push(ReadinessIssue {
                code: "quick_play_unsupported_version",
                title: format!("Quick play unavailable on Minecraft {}", input.minecraft_version),
                message: format!(
                    "Minecraft {} will open to the title screen — direct world and server join requires Minecraft 1.20 or newer.",
                    input.minecraft_version
                ),
                severity: ReadinessSeverity::Advisory,
                action: None,
            });
        } else if matches!(quick_play, QuickPlayKind::Multiplayer { .. })
            && matches!(input.account, AccountReadiness::ReadyOffline { .. })
        {
            issues.push(ReadinessIssue {
                code: "quick_play_multiplayer_offline",
                title: "Joining with an offline account".into(),
                message: "Online-mode servers require a Microsoft account. Switch accounts if the server rejects offline play.".into(),
                severity: ReadinessSeverity::Advisory,
                action: Some(ReadinessAction::ChooseAccount),
            });
        }
    }

    issues
}

/// Returns `true` unless `version` is a release version older than Minecraft 1.20 (which predates `--quickPlay*`).
/// Snapshots and unfamiliar version strings return `true` so we never emit a false warning.
pub fn supports_quick_play(version: &str) -> bool {
    let mut parts = version.split('.');
    let Some(major) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return true;
    };
    if major >= 2 {
        return true;
    }
    if major == 0 {
        return false;
    }
    let Some(minor) = parts.next().and_then(|p| p.split(['-', '+']).next()).and_then(|p| p.parse::<u32>().ok()) else {
        return true;
    };
    minor >= 20
}

fn unique_names(conflicts: &[ModConflict]) -> String {
    let mut names = Vec::new();
    for conflict in conflicts {
        if !names.iter().any(|existing: &String| existing == &conflict.display_name) {
            names.push(conflict.display_name.clone());
        }
    }
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_input() -> ReadinessInput {
        ReadinessInput {
            instance_name: "Survival".into(),
            minecraft_version: "26.3".into(),
            already_launching: false,
            account: AccountReadiness::ReadyMicrosoft {
                username: "Steve".into(),
            },
            custom_java: CustomJavaReadiness::Managed,
            memory: MemoryReadiness::Default,
            quick_play: None,
            active_ephemera_conflicts: vec![],
            active_client_breaks: vec![],
        }
    }

    #[test]
    fn ready_instance_has_no_issues() {
        assert!(evaluate(&ready_input()).is_empty());
    }

    #[test]
    fn account_java_memory_and_mod_blockers_return_fix_actions() {
        let mut input = ready_input();
        input.account = AccountReadiness::NoAccounts;
        input.custom_java = CustomJavaReadiness::NotFound("C:/missing/java.exe".into());
        input.memory = MemoryReadiness::Invalid { min: 4096, max: 2048 };
        input.active_ephemera_conflicts.push(ModConflict {
            kind: ConflictKind::RendererConflict,
            file_name: "sodium.jar".into(),
            mod_id: "sodium".into(),
            display_name: "Sodium".into(),
            reason: "Sodium conflicts".into(),
        });

        let issues = evaluate(&input);
        assert_eq!(issues.len(), 4);
        assert!(issues.iter().all(|i| i.severity == ReadinessSeverity::Blocker));
        assert_eq!(issues[0].action, Some(ReadinessAction::SignIn));
        assert_eq!(issues[1].action, Some(ReadinessAction::OpenSettings));
        assert_eq!(issues[2].action, Some(ReadinessAction::OpenSettings));
        assert_eq!(issues[3].action, Some(ReadinessAction::OpenMods));
    }

    #[test]
    fn quick_play_checks_missing_worlds_offline_realms_and_old_versions() {
        let mut missing_world = ready_input();
        missing_world.quick_play = Some(QuickPlayKind::Singleplayer {
            world_name: "OldWorld".into(),
            world_exists: false,
        });
        let issues = evaluate(&missing_world);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, ReadinessSeverity::Blocker);
        assert_eq!(issues[0].action, Some(ReadinessAction::OpenWorlds));

        let mut old_mc = ready_input();
        old_mc.minecraft_version = "1.19.4".into();
        old_mc.quick_play = Some(QuickPlayKind::Multiplayer {
            address: "play.example.net".into(),
        });
        let issues = evaluate(&old_mc);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, ReadinessSeverity::Advisory);

        let mut offline_mp = ready_input();
        offline_mp.account = AccountReadiness::ReadyOffline {
            username: "Offline".into(),
        };
        offline_mp.quick_play = Some(QuickPlayKind::Multiplayer {
            address: "play.example.net".into(),
        });
        let issues = evaluate(&offline_mp);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, ReadinessSeverity::Advisory);
        assert_eq!(issues[0].action, Some(ReadinessAction::ChooseAccount));

        let mut offline_realms = ready_input();
        offline_realms.account = AccountReadiness::ReadyOffline {
            username: "Offline".into(),
        };
        offline_realms.quick_play = Some(QuickPlayKind::Realms { id: "123".into() });
        let issues = evaluate(&offline_realms);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, ReadinessSeverity::Blocker);
    }

    #[test]
    fn quick_play_version_detection_handles_modern_and_legacy_versions() {
        assert!(supports_quick_play("26.3"));
        assert!(supports_quick_play("1.21.11"));
        assert!(supports_quick_play("1.20"));
        assert!(supports_quick_play("1.20.1"));
        assert!(supports_quick_play("24w14a"));
        assert!(!supports_quick_play("1.19.4"));
        assert!(!supports_quick_play("1.12.2"));
        assert!(!supports_quick_play("1.8.9"));
    }
}
