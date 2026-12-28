use std::{path::Path, sync::{Arc, atomic::AtomicBool}};

use parking_lot::Mutex;

use bridge::{
    handle::BackendHandle,
    install::ContentInstall,
    instance::{InstanceID, InstanceContentID, InstanceStatus},
    message::{MessageToBackend, QuickPlayLaunch},
    modal_action::ModalAction,
};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, Root, Theme, scroll::ScrollableElement, v_flex};
use rustc_hash::FxHashSet;

use crate::{Backwards, CloseWindow, Forwards, OpenSettings, entity::DataEntities, game_output::{GameOutput, GameOutputRoot}, interface_config::{InterfaceConfig, LiveGameOutputDisplay}, modals, pages::instance::instance_page::InstanceSubpageType, ui::{LauncherUI, PageType}};

pub struct LauncherRootGlobal {
    // A hidden window should release its cached pages, subscriptions and rendering state.
    pub ui: WeakEntity<LauncherUI>,
    pub instances: Entity<crate::entity::instance::InstanceEntries>,
}

impl Global for LauncherRootGlobal {}

pub struct LauncherRoot {
    pub ui: Entity<LauncherUI>,
    acknowledge_update: bool,
    data: DataEntities,
    focus_handle: FocusHandle,
}

impl LauncherRoot {
    pub fn new(
        data: &DataEntities,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let launcher_ui = cx.new(|cx| LauncherUI::new(data, window, cx));

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        Self {
            ui: launcher_ui,
            acknowledge_update: std::env::var_os("AURORA_UPDATE_TOKEN").is_some(),
            data: data.clone(),
            focus_handle,
        }
    }
}

static RENDER_CUSTOM_TITLEBAR: AtomicBool = AtomicBool::new(true);

/// Outline the floating window without taking space from the native resize targets.
pub(crate) fn window_frame(window: &Window, cx: &App) -> impl IntoElement {
    use crate::aurora_ui::tokens::{FRAME_RADIUS, FRAME_STROKE};

    let framed = should_render_custom_titlebar() && !window.is_maximized() && !window.is_fullscreen();
    div().absolute().top_0().left_0().size_full().when(framed, |this| {
        this.rounded(FRAME_RADIUS).border(FRAME_STROKE).border_color(cx.theme().window_border)
    })
}

pub(crate) fn should_render_custom_titlebar() -> bool {
    RENDER_CUSTOM_TITLEBAR.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate)fn set_should_render_custom_titlebar(value: bool) {
    RENDER_CUSTOM_TITLEBAR.store(value, std::sync::atomic::Ordering::Relaxed);
}

impl Render for LauncherRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(message) = &*self.data.panic_messages.deadlock_message.read() {
            let purple = Hsla {
                h: 0.8333333333,
                s: 1.,
                l: 0.25,
                a: 1.,
            };
            return v_flex().size_full().text_color(gpui::white()).bg(purple).child(message.clone()).overflow_y_scrollbar().into_any_element();
        }
        if let Some(message) = &*self.data.panic_messages.panic_message.read() {
            return v_flex().size_full().text_color(gpui::white()).bg(gpui::blue()).child(message.clone()).overflow_y_scrollbar().into_any_element();
        }
        if self.data.backend_handle.is_closed() {
            return v_flex().size_full().text_color(gpui::white()).bg(gpui::red()).child(t::system::backend_shutdown()).into_any_element();
        }

        if std::mem::take(&mut self.acknowledge_update) {
            let backend = self.data.backend_handle.clone();
            let errors = self.data.panic_messages.clone();
            window.on_next_frame(move |_, _| {
                if errors.panic_message.read().is_none() && errors.deadlock_message.read().is_none() {
                    backend.send(bridge::message::MessageToBackend::UpdateWindowReady);
                }
            });
        }

        if cx.theme().sheet.margin_top != Pixels::ZERO {
            Theme::global_mut(cx).sheet.margin_top = Pixels::ZERO;
        }

        let sheet_layer = Root::render_sheet_layer(window, cx);
        let dialog_layer = Root::render_dialog_layer(window, cx);
        let notification_layer = Root::render_notification_layer(window, cx);

        v_flex()
            .size_full()
            .relative()
            .capture_any_mouse_down(|_, _, _| bridge::quit::mark_activity())
            .on_scroll_wheel(|_, _, _| bridge::quit::mark_activity())
            .child(self.ui.clone())
            .child(window_frame(window, cx))
            .children(sheet_layer)
            .children(dialog_layer)
            .children(notification_layer)
            .track_focus(&self.focus_handle)
            .on_action(|_: &CloseWindow, window, _| {
                window.remove_window();
            })
            .on_action({
                let data = self.data.clone();
                move |_: &OpenSettings, window, cx| {
                    crate::settings::open_settings_window(window, &data, cx);
                }
            })
            .on_action({
                let ui = self.ui.clone();
                move |_: &Backwards, window, cx| {
                    ui.update(cx, |ui, cx| {
                        ui.nav_backwards(window, cx);
                    });
                }
            })
            .on_action({
                let ui = self.ui.clone();
                move |_: &Forwards, window, cx| {
                    ui.update(cx, |ui, cx| {
                        ui.nav_forwards(window, cx);
                    });
                }
            })
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), {
                let ui = self.ui.clone();
                move |_, window, cx| {
                    ui.update(cx, |ui, cx| {
                        ui.nav_backwards(window, cx);
                    });
                }
            })
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), {
                let ui = self.ui.clone();
                move |_, window, cx| {
                    ui.update(cx, |ui, cx| {
                        ui.nav_forwards(window, cx);
                    });
                }
            })
            .into_any_element()
    }
}

pub fn start_new_account_login(
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let modal_action = ModalAction::default();

    backend_handle.send(MessageToBackend::AddNewAccount {
        modal_action: modal_action.clone(),
    });

    let title = t::account::add::title();
    modals::generic::show_modal(window, cx, title.into(), t::account::add::error().into(), modal_action);
}

pub(crate) fn instance_entry(id: InstanceID, cx: &App) -> Option<Entity<crate::entity::instance::InstanceEntry>> {
    cx.try_global::<LauncherRootGlobal>()?.instances.read(cx).entries.get(&id).cloned()
}

pub(crate) fn instance_is_stopped(id: InstanceID, cx: &App) -> bool {
    instance_entry(id, cx).is_some_and(|entry| entry.read(cx).status == InstanceStatus::NotRunning)
}

pub fn start_instance(
    id: InstanceID,
    name: SharedString,
    quick_play: Option<QuickPlayLaunch>,
    data: &DataEntities,
    window: &mut Window,
    cx: &mut App,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    data.backend_handle.send(MessageToBackend::CheckPlayReadiness {
        id,
        quick_play: quick_play.clone(),
        channel: tx,
    });

    let window_handle = window.window_handle();
    let data = data.clone();
    cx.spawn(async move |cx| {
        let result = rx.await;
        _ = cx.update_window(window_handle, |_, window, cx| {
            let Ok(result) = result else {
                crate::readiness::push_action_error(t::aurora::launcher_no_response(), window, cx);
                return;
            };
            for notice in result.notices {
                crate::readiness::push_readiness_notice(notice, &data, window, cx);
            }
            if result.ready {
                launch_instance_now(id, name, quick_play, false, &data, window, cx);
            }
        });
    })
    .detach();
}

pub fn start_instance_offline(
    id: InstanceID,
    name: SharedString,
    quick_play: Option<QuickPlayLaunch>,
    data: &DataEntities,
    window: &mut Window,
    cx: &mut App,
) {
    launch_instance_now(id, name, quick_play, true, data, window, cx);
}

fn launch_instance_now(
    id: InstanceID,
    name: SharedString,
    quick_play: Option<QuickPlayLaunch>,
    offline: bool,
    data: &DataEntities,
    window: &mut Window,
    cx: &mut App,
) {
    if !instance_is_stopped(id, cx) {
        return;
    }
    let modal_action = ModalAction::default();

    // Remove any stale live game outputs
    if let Some(instance_entry) = data.instances.read(cx).entries.get(&id).cloned() {
        instance_entry.update(cx, |entry, _| {
            entry.live_game_output = None;
        });
    };

    let (sender, receiver) = tokio::sync::oneshot::channel();

    let live_game_output_display = InterfaceConfig::get(cx).live_game_output_display;
    let live_game_output = if live_game_output_display == LiveGameOutputDisplay::Hidden {
        None
    } else {
        Some(sender)
    };

    data.backend_handle.send(MessageToBackend::StartInstance {
        id,
        quick_play,
        offline,
        live_game_output,
        modal_action: modal_action.clone(),
    });

    let title: SharedString = t::instance::start::title(&name).into();
    modals::generic::show_modal(window, cx, title, t::instance::start::error().into(), modal_action);

    let window_handle = window.window_handle();
    let data = data.clone();
    cx.spawn(async move |cx| {
        let Ok(receiver) = receiver.await else {
            return;
        };

        match live_game_output_display {
            LiveGameOutputDisplay::Hidden => {},
            LiveGameOutputDisplay::SeparateWindow => {
                let options = WindowOptions {
                    app_id: Some("AuroraLauncher".into()),
                    window_min_size: Some(size(px(360.0), px(240.0))),
                    titlebar: Some(TitlebarOptions {
                        title: Some(t::system::game_output().into()),
                        ..Default::default()
                    }),
                    window_decorations: Some(WindowDecorations::Server),
                    ..Default::default()
                };
                _ = cx.open_window(options, |window, cx| {
                    #[cfg(windows)]
                    crate::handle_windows_close(window, cx);
                    let game_output = cx.new(|cx| GameOutput::new(receiver, cx));
                    let game_output_root = cx.new(|cx| GameOutputRoot::new(game_output.clone(), window, cx));
                    window.activate_window();
                    cx.new(|cx| Root::new(game_output_root, window, cx))
                });
            },
            LiveGameOutputDisplay::TabOnInstancePage => {
                _ = cx.update_window(window_handle, |_, window, cx| {
                    let game_output = cx.new(|cx| GameOutput::new(receiver, cx));
                    let game_output_root = cx.new(|cx| GameOutputRoot::new(game_output.clone(), window, cx));

                    let Some(instance_entry) = data.instances.read(cx).entries.get(&id).cloned() else {
                        return;
                    };

                    instance_entry.update(cx, |entry, _| {
                        entry.live_game_output = Some(game_output_root);
                    });

                    let config = InterfaceConfig::get(cx);
                    if matches!(&config.main_page, PageType::InstancePage { name: page_name } if page_name == &name)
                        && config.instance_subpage != InstanceSubpageType::LiveGameOutput
                    {
                        InterfaceConfig::get_mut(cx).instance_subpage = InstanceSubpageType::LiveGameOutput;
                    }
                });
            },
        }
    }).detach();
}

pub fn start_install(
    content_install: ContentInstall,
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let modal_action = ModalAction::default();

    backend_handle.send(MessageToBackend::InstallContent {
        content: content_install.clone(),
        modal_action: modal_action.clone(),
    });

    modals::generic::show_notification(window, cx, t::instance::content::install::error().into(), modal_action);
}

pub fn change_mod_version(
    content_install: ContentInstall,
    hash: u64,
    updating: &Arc<Mutex<FxHashSet<u64>>>,
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let modal_action = ModalAction::default();

    updating.lock().insert(hash);
    modal_action.add_finish_effect({
        let updating = updating.clone();
        move || {
            updating.lock().remove(&hash);
        }
    });

    backend_handle.send(MessageToBackend::InstallContent {
        content: content_install.clone(),
        modal_action: modal_action.clone(),
    });

    modals::generic::show_notification(window, cx, t::instance::content::install::error().into(), modal_action);
}

pub fn start_update_check(
    instance: InstanceID,
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let modal_action = ModalAction::default();

    backend_handle.send(MessageToBackend::UpdateCheck {
        instance,
        modal_action: modal_action.clone(),
    });

    let title: SharedString = t::instance::content::update::check::title().into();
    modals::generic::show_modal(window, cx, title, t::instance::content::update::check::error().into(), modal_action);
}

pub fn update_single_mod(
    instance: InstanceID,
    mod_id: InstanceContentID,
    hash: u64,
    updating: &Arc<Mutex<FxHashSet<u64>>>,
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let modal_action = ModalAction::default();

    updating.lock().insert(hash);
    modal_action.add_finish_effect({
        let updating = updating.clone();
        move || {
            updating.lock().remove(&hash);
        }
    });

    backend_handle.send(MessageToBackend::UpdateContent {
        instance,
        content_id: mod_id,
        modal_action: modal_action.clone(),
    });

    modals::generic::show_notification(window, cx, t::instance::content::update::download::error().into(), modal_action);
}

pub fn upload_log_file(
    path: Arc<Path>,
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let modal_action = ModalAction::default();

    backend_handle.send(MessageToBackend::UploadLogFile {
        path,
        modal_action: modal_action.clone(),
    });

    let title: SharedString = t::instance::logs::upload::title().into();
    modals::generic::show_modal(window, cx, title, t::instance::logs::upload::error().into(), modal_action);
}

pub fn switch_page(
    page: PageType,
    breadcrumbs: &[PageType],
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(ui) = cx.try_global::<LauncherRootGlobal>().and_then(|global| global.ui.upgrade()) {
        ui.update(cx, |ui, cx| {
            ui.switch_page(page, breadcrumbs, window, cx);
        });
    }
}
