//! Animated fading play-readiness notifications with one-click fix actions.

use bridge::message::{PlayReadinessAction, PlayReadinessNotice};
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

struct PlayReadinessNoticeId;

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

    let mut notification = Notification::new()
        .id1::<PlayReadinessNoticeId>(title.clone())
        .with_type(notification_type)
        .title(title)
        .message(message);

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
