//! Animated fading play-readiness notifications with one-click fix actions.

use bridge::{
    instance::InstanceID,
    message::{
        CrashDiagnosisAction, CrashDiagnosisSummary, MessageToBackend, PlayReadinessAction, PlayReadinessNotice,
    },
};
use gpui::{App, SharedString, Window};
use gpui_component::{
    Placement, WindowExt,
    button::{Button, ButtonVariants},
    notification::{Notification, NotificationType},
};

use crate::{
    entity::DataEntities, interface_config::InterfaceConfig, pages::instance::instance_page::InstanceSubpageType, root,
    ui::PageType,
};

pub(crate) fn push_action_error(message: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    let note: Notification = (NotificationType::Warning, message.into()).into();
    window.push_notification(note.autohide(true), cx);
}

pub(crate) fn confirm_mod_bisect(
    on_confirm: impl Fn(&mut Window, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    crate::modals::add_aurora::confirm_action(
        t::aurora::bisect_title(),
        "The launcher will temporarily disable some mods so you can test which ones cause the crash. You can restore the original settings at any time.",
        "Start testing",
        on_confirm,
        window,
        cx,
    );
}

struct PlayReadinessNoticeId;
struct CrashDiagnosisNoticeId;

/// Displays an unexpected game-exit crash diagnosis as an animated fading notification with a one-click fix action.
pub fn push_crash_notification(
    id: InstanceID,
    instance_name: std::sync::Arc<str>,
    diagnosis: CrashDiagnosisSummary,
    data: &DataEntities,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(t::aurora::crash_notification_title(
        instance_name.as_ref(),
        diagnosis.title.as_ref(),
    ));
    let message = SharedString::from(diagnosis.message.to_string());
    let action = diagnosis.suggested_action.unwrap_or(CrashDiagnosisAction::OpenLogs);
    let label = crash_action_label(action);
    let data = data.clone();

    let notification = Notification::new()
        .id1::<CrashDiagnosisNoticeId>(title.clone())
        .with_type(NotificationType::Warning)
        .title(title)
        .message(message)
        .action(move |_, _, cx| {
            let data = data.clone();
            Button::new("crash_fix")
                .primary()
                .label(label)
                .on_click(cx.listener(move |note, _, window, cx| {
                    note.dismiss(window, cx);
                    execute_crash_action(id, action, &data, window, cx);
                }))
        })
        .autohide(true);

    window.push_notification(notification, cx);
}

pub fn crash_action_label(action: CrashDiagnosisAction) -> &'static str {
    match action {
        CrashDiagnosisAction::OpenMods => t::aurora::readiness_review_mods(),
        CrashDiagnosisAction::OpenSettings => t::aurora::readiness_open_settings(),
        CrashDiagnosisAction::OpenConfigFolder => t::aurora::crash_open_config(),
        CrashDiagnosisAction::OpenLogs => t::aurora::crash_open_logs(),
        CrashDiagnosisAction::StartModBisect => t::aurora::bisect_start(),
    }
}

pub fn execute_crash_action(
    id: InstanceID,
    action: CrashDiagnosisAction,
    data: &DataEntities,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(instance) = root::instance_entry(id, cx) else {
        return;
    };
    let instance_name = std::sync::Arc::from(instance.read(cx).name.as_str());
    match action {
        CrashDiagnosisAction::OpenMods => {
            open_instance_tab(instance_name, InstanceSubpageType::Mods, window, cx);
        },
        CrashDiagnosisAction::OpenSettings => {
            open_instance_tab(instance_name, InstanceSubpageType::Settings, window, cx);
        },
        CrashDiagnosisAction::OpenLogs => {
            open_instance_tab(instance_name, InstanceSubpageType::Logs, window, cx);
        },
        CrashDiagnosisAction::OpenConfigFolder => {
            let config_dir = data
                .instances
                .read(cx)
                .entries
                .get(&id)
                .map(|entry| entry.read(cx).dot_minecraft_folder.join("config"));
            if let Some(dir) = config_dir {
                crate::open_folder(&dir, window, cx);
            }
        },
        CrashDiagnosisAction::StartModBisect => {
            if !root::instance_is_stopped(id, cx) {
                push_action_error(t::aurora::close_minecraft_first(), window, cx);
                return;
            }
            let backend = data.backend_handle.clone();
            confirm_mod_bisect(
                move |window, cx| {
                    if !root::instance_is_stopped(id, cx) {
                        push_action_error(t::aurora::close_minecraft_first(), window, cx);
                        return;
                    }
                    let instance_name = instance_name.clone();
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    backend.send(MessageToBackend::StartModBisect { id, channel: tx });
                    window
                        .spawn(cx, async move |cx| {
                            let result = rx.await;
                            _ = cx.update(|window, cx| {
                                match result {
                                    Ok(Ok(_)) => open_instance_tab(instance_name, InstanceSubpageType::Mods, window, cx),
                                    Ok(Err(err)) if err.contains("already in progress") => {
                                        open_instance_tab(instance_name, InstanceSubpageType::Mods, window, cx);
                                    },
                                    Ok(Err(err)) => push_action_error(err.to_string(), window, cx),
                                    Err(_) => push_action_error(t::aurora::launcher_no_response(), window, cx),
                                }
                            });
                        })
                        .detach();
                },
                window,
                cx,
            );
        },
    }
}

/// Displays a play-readiness blocker or quick-play advisory as an animated fading notification with an optional
/// one-click fix action.
pub fn push_readiness_notice(notice: PlayReadinessNotice, data: &DataEntities, window: &mut Window, cx: &mut App) {
    let notification_type = if notice.is_blocker {
        NotificationType::Warning
    } else {
        NotificationType::Info
    };
    let title = SharedString::from(notice.title.to_string());
    let message = SharedString::from(notice.message.to_string());

    let key = match &notice.action {
        Some(PlayReadinessAction::OpenMods { instance_name }
            | PlayReadinessAction::OpenSettings { instance_name }
            | PlayReadinessAction::OpenWorlds { instance_name }) => {
            SharedString::from(format!("{title}\n{instance_name}"))
        },
        Some(PlayReadinessAction::PlayOffline { id, .. }) => {
            SharedString::from(format!("{title}\n{}:{}", id.index, id.generation))
        },
        _ => SharedString::from(format!("{title}\n{message}")),
    };
    let mut notification = Notification::new()
        .id1::<PlayReadinessNoticeId>(key)
        .with_type(notification_type)
        .title(title)
        .message(message)
        .autohide(true);

    if let Some(action) = notice.action {
        let label = action_label(&action);
        let data = data.clone();
        notification = notification
            .action(move |_, _, cx| {
                let data = data.clone();
                let action = action.clone();
                Button::new("readiness_fix")
                    .primary()
                    .label(label)
                    .on_click(cx.listener(move |note, _, window, cx| {
                        note.dismiss(window, cx);
                        execute_action(action.clone(), &data, window, cx);
                    }))
            })
            // Keep fading autohide behavior (pauses while hovered) even with a fix button.
            .autohide(true);
    }

    window.push_notification(notification, cx);
}

fn action_label(action: &PlayReadinessAction) -> &'static str {
    match action {
        PlayReadinessAction::SignIn => t::aurora::readiness_sign_in(),
        PlayReadinessAction::ChooseAccount => t::aurora::readiness_choose_account(),
        PlayReadinessAction::OpenMods { .. } => t::aurora::readiness_review_mods(),
        PlayReadinessAction::OpenSettings { .. } => t::aurora::readiness_open_settings(),
        PlayReadinessAction::OpenWorlds { .. } => t::aurora::readiness_open_worlds(),
        PlayReadinessAction::PlayOffline { .. } => t::aurora::readiness_play_offline(),
    }
}

fn execute_action(action: PlayReadinessAction, data: &DataEntities, window: &mut Window, cx: &mut App) {
    match action {
        PlayReadinessAction::SignIn => {
            root::start_new_account_login(&data.backend_handle, window, cx);
        },
        PlayReadinessAction::ChooseAccount => {
            let build = crate::modals::accounts::build_accounts_sheet(data, window, cx);
            window.open_sheet_at(Placement::Left, cx, build);
        },
        PlayReadinessAction::OpenMods { instance_name } => {
            open_instance_tab(instance_name, InstanceSubpageType::Mods, window, cx);
        },
        PlayReadinessAction::OpenSettings { instance_name } => {
            open_instance_tab(instance_name, InstanceSubpageType::Settings, window, cx);
        },
        PlayReadinessAction::OpenWorlds { instance_name } => {
            open_instance_tab(instance_name, InstanceSubpageType::Worlds, window, cx);
        },
        PlayReadinessAction::PlayOffline {
            id,
            instance_name,
            quick_play,
        } => {
            root::start_instance_offline(
                id,
                SharedString::from(instance_name.to_string()),
                quick_play,
                data,
                window,
                cx,
            );
        },
    }
}

fn open_instance_tab(instance_name: std::sync::Arc<str>, tab: InstanceSubpageType, window: &mut Window, cx: &mut App) {
    InterfaceConfig::get_mut(cx).instance_subpage = tab;
    root::switch_page(
        PageType::InstancePage {
            name: SharedString::from(instance_name.to_string()),
        },
        &[PageType::Instances],
        window,
        cx,
    );
}
