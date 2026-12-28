use std::sync::{Arc, atomic::AtomicBool};

use bridge::{
    instance::{GameActivity, InstanceStatus},
    message::{BridgeNotificationType, MessageToFrontend},
    quit::QuitCoordinator,
};
use gpui::{AnyWindowHandle, App, SharedString, Window};
use gpui_component::{notification::{Notification, NotificationType}, Root, WindowExt};

use crate::{entity::{DataEntities, account::AccountEntries, instance::{ContentStates, InstanceEntries}, metadata::FrontendMetadata}, interface_config::InterfaceConfig, root::LauncherRoot};

pub(crate) struct PendingRestart(pub Arc<QuitCoordinator>);
impl gpui::Global for PendingRestart {}

pub struct Processor {
    data: DataEntities,
    main_window_handle: Option<AnyWindowHandle>,
    main_window_hidden: Arc<AtomicBool>,
    motion_before_play: Option<bool>,
    waiting_for_window: Vec<MessageToFrontend>,
    quit_coordinator: Arc<QuitCoordinator>,
}

impl Processor {
    pub fn new(
        data: DataEntities,
        main_window_hidden: Arc<AtomicBool>,
        quit_coordinator: Arc<QuitCoordinator>,
    ) -> Self {
        Self {
            data,
            main_window_handle: None,
            main_window_hidden,
            motion_before_play: None,
            waiting_for_window: Vec::new(),
            quit_coordinator,
        }
    }

    pub fn set_main_window_handle(&mut self, window: AnyWindowHandle, cx: &mut App) {
        self.main_window_handle = Some(window);
        self.process_messages_waiting_for_window(cx);
    }

    pub fn process_messages_waiting_for_window(&mut self, cx: &mut App) {
        for message in std::mem::take(&mut self.waiting_for_window) {
            self.process(message, cx);
        }
    }

    fn restore_after_play(&mut self, cx: &mut App) {
        if self.main_window_handle.is_some() || !self.main_window_hidden.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let instances = self.data.instances.read(cx);
        let activity = GameActivity::from_statuses(instances.entries.values().map(|entry| entry.read(cx).status));
        if activity != GameActivity::Playing {
            // A pending launch can still need the main window for sign-in or errors.
            self.process(MessageToFrontend::OpenOrFocusMainWindow, cx);
        }
    }

    #[inline(always)]
    pub fn with_main_window(&mut self, message: MessageToFrontend, cx: &mut App, func: impl FnOnce(&mut Processor, MessageToFrontend, &mut Window, &mut App)) {
        let Some(handle) = self.main_window_handle else {
            self.waiting_for_window.push(message);
            return;
        };

        _ = handle.update(cx, |_, window, cx| {
            (func)(self, message, window, cx);
        });
    }

    pub fn process(&mut self, message: MessageToFrontend, cx: &mut App) {
        match message {
            MessageToFrontend::CompetitivePreferences { saved, requested } => {
                if cx.global_mut::<crate::settings::CompetitivePreferences>().receive(saved, requested) {
                    cx.refresh_windows();
                }
            },
            MessageToFrontend::JavaLaunchDefaults {
                manual_workers,
                manual_heap,
                manual_gc,
                reduced_count,
            } => {
                let defaults = crate::entity::JavaLaunchDefaults {
                    manual_workers,
                    manual_heap,
                    manual_gc,
                    reduced_count,
                };
                if cx.global::<crate::entity::JavaLaunchDefaults>() != &defaults {
                    cx.set_global(defaults);
                    cx.refresh_windows();
                }
            },
            MessageToFrontend::GameplayActivity {
                session,
                quiet_launcher,
                defer_network,
            } => {
                // Stop repeating GPUI animations (spinners, placeholders and animated images)
                // during quiet play. A live bandwidth edit must not overwrite the saved preference.
                if quiet_launcher {
                    self.motion_before_play.get_or_insert_with(|| cx.reduce_motion());
                    cx.set_reduce_motion(true);
                } else if let Some(saved) = self.motion_before_play.take() {
                    cx.set_reduce_motion(saved);
                }
                cx.set_global(crate::entity::GameplayActivity {
                    session,
                    quiet_launcher,
                    defer_network,
                });
                cx.refresh_windows();
            },
            MessageToFrontend::AccountsUpdated {
                accounts,
                selected_account,
            } => {
                AccountEntries::set(&self.data.accounts, accounts, selected_account, cx);
            },
            MessageToFrontend::InstanceAdded {
                id,
                name,
                icon,
                root_path,
                dot_minecraft_folder,
                configuration,
                playtime,
                worlds_state,
                servers_state,
                content_states
            } => {
                InstanceEntries::add(
                    &self.data.instances,
                    id,
                    name.as_str().into(),
                    icon,
                    root_path,
                    dot_minecraft_folder,
                    configuration,
                    playtime,
                    worlds_state,
                    servers_state,
                    ContentStates::new(id, content_states, self.data.backend_handle.clone()),
                    cx,
                );
            },
            MessageToFrontend::InstanceRemoved { id } => {
                InstanceEntries::remove(&self.data.instances, id, cx);
                self.restore_after_play(cx);
            },
            MessageToFrontend::InstanceModified {
                id,
                name,
                icon,
                root_path,
                dot_minecraft_folder,
                configuration,
                playtime,
                status,
            } => {
                if status == InstanceStatus::Running
                    && InterfaceConfig::get(cx).hide_main_window_on_launch
                    && self
                        .data
                        .instances
                        .read(cx)
                        .entries
                        .get(&id)
                        .is_some_and(|entry| entry.read(cx).status != InstanceStatus::Running)
                    && let Some(handle) = self.main_window_handle.take()
                {
                    self.main_window_hidden.store(true, std::sync::atomic::Ordering::SeqCst);
                    if handle.update(cx, |_, window, _| window.remove_window()).is_err() {
                        self.main_window_hidden.store(false, std::sync::atomic::Ordering::SeqCst);
                    }
                }

                InstanceEntries::modify(
                    &self.data.instances,
                    id,
                    name.as_str().into(),
                    icon,
                    root_path,
                    dot_minecraft_folder,
                    configuration,
                    playtime,
                    status,
                    cx,
                );
                if matches!(status, InstanceStatus::NotRunning | InstanceStatus::Launching) {
                    self.restore_after_play(cx);
                }
            },
            MessageToFrontend::InstancePlaytimeUpdated { id, playtime } => {
                InstanceEntries::set_playtime(&self.data.instances, id, playtime, cx);
            },
            MessageToFrontend::InstanceWorldsUpdated { id, worlds } => {
                InstanceEntries::set_worlds(&self.data.instances, id, worlds, cx);
            },
            MessageToFrontend::InstanceServersUpdated { id, servers } => {
                InstanceEntries::set_servers(&self.data.instances, id, servers, cx);
            },
            MessageToFrontend::InstanceContentUpdated { id, content_folder, content } => {
                InstanceEntries::set_content(&self.data.instances, id, content_folder, content, cx);
            },
            MessageToFrontend::AddNotification { .. } => {
                self.with_main_window(message, cx, |_, message, window, cx| {
                    let MessageToFrontend::AddNotification { notification_type, message } = message else {
                        unreachable!();
                    };

                    let installer = notification_type == BridgeNotificationType::InstallerRequired;
                    let updated = notification_type == BridgeNotificationType::Updated;
                    let notification_type = match notification_type {
                        BridgeNotificationType::InstallerRequired => NotificationType::Warning,
                        BridgeNotificationType::Updated => NotificationType::Success,
                        BridgeNotificationType::Success => NotificationType::Success,
                        BridgeNotificationType::Info => NotificationType::Info,
                        BridgeNotificationType::Error => NotificationType::Error,
                        BridgeNotificationType::Warning => NotificationType::Warning,
                    };
                    let mut notification: Notification = (notification_type, SharedString::from(message)).into();
                    if installer {
                        notification = notification.on_click(|_, _, cx| {
                            cx.open_url("https://github.com/kalibsolomon-pixel/Aurora-Launcher/releases/latest");
                        });
                    }
                    if updated {
                        notification = notification.on_click(|_, window, cx| {
                            crate::root::switch_page(crate::ui::PageType::WhatsNew, &[], window, cx);
                        });
                    }
                    if let NotificationType::Error = notification_type {
                        notification = notification.autohide(false);
                    }
                    window.push_notification(notification, cx);
                });
            },
            MessageToFrontend::PlayReadinessNotice(_) => {
                self.with_main_window(message, cx, |processor, message, window, cx| {
                    let MessageToFrontend::PlayReadinessNotice(notice) = message else {
                        unreachable!();
                    };
                    crate::readiness::push_readiness_notice(notice, &processor.data, window, cx);
                });
            },
            MessageToFrontend::InstanceCrashed { .. } => {
                self.with_main_window(message, cx, |processor, message, window, cx| {
                    let MessageToFrontend::InstanceCrashed { id, instance_name, diagnosis, .. } = message else {
                        unreachable!();
                    };
                    crate::readiness::push_crash_notification(id, instance_name, diagnosis, &processor.data, window, cx);
                });
            },
            MessageToFrontend::Refresh => {
                let Some(handle) = self.main_window_handle else {
                    return;
                };
                _ = handle.update(cx, |_, window, _| {
                    window.refresh();
                });
            },
            MessageToFrontend::RestartForUpdate => {
                if InterfaceConfig::get(cx).manual_updates {
                    return;
                }
                if bridge::quit::has_user_activity()
                    || self.main_window_handle.is_none()
                    || cx.windows().len() != 1
                {
                    cx.set_global(PendingRestart(self.quit_coordinator.clone()));
                    cx.refresh_windows();
                } else {
                    bridge::quit::request_restart();
                    self.quit_coordinator.set_can_quit(true);
                }
            },
            MessageToFrontend::Quit => {
                cx.quit();
            },
            MessageToFrontend::MoveInstanceToTop { id } => {
                InstanceEntries::move_to_top(&self.data.instances, id, cx);
            },
            MessageToFrontend::MetadataResult { request, result, keep_alive_handle } => {
                FrontendMetadata::set(&self.data.metadata, request, result, keep_alive_handle, cx);
            },
            MessageToFrontend::SkinLibraryUpdated { skin_library } => {
                self.data.set_skin_library(skin_library, cx);
            },
            MessageToFrontend::UpdateAvailable { .. } => {
                self.with_main_window(message, cx, |_, message, window, cx| {
                    let MessageToFrontend::UpdateAvailable { update } = message else {
                        unreachable!();
                    };

                    if let Some(root) = window.root::<Root>().flatten() {
                        if let Ok(launcher_root) = root.read(cx).view().clone().downcast::<LauncherRoot>() {
                            launcher_root.update(cx, |launcher_root, cx| {
                                launcher_root.ui.update(cx, |ui, cx| {
                                    ui.update = Some(update);
                                    cx.notify();
                                });
                            });
                        }
                    }
                });
            },
            MessageToFrontend::ManualCurseforgeDownloadsRequired { request: _ } => {
                self.with_main_window(message, cx, |_processor, message, window, cx| {
                    let MessageToFrontend::ManualCurseforgeDownloadsRequired { request } = message else { unreachable!() };
                    crate::modals::manual_curseforge_downloads::open(request, window, cx);
                });
            },
            MessageToFrontend::OpenOrFocusMainWindow => {
                self.quit_coordinator.set_can_quit(false);

                if let Some(handle) = self.main_window_handle {
                    bridge::quit::mark_activity();
                    let res = handle.update(cx, |_, window, _| {
                        window.activate_window();
                    });
                    if res.is_ok() {
                        return;
                    }
                }

                self.main_window_handle = Some(crate::open_main_window(&self.data, cx));
                self.main_window_hidden.store(false, std::sync::atomic::Ordering::SeqCst);
                self.process_messages_waiting_for_window(cx);
            }
        }
    }
}
