#![deny(unused_must_use)]

use std::{
    borrow::Cow, path::{Path, PathBuf}, sync::{Arc, atomic::AtomicBool}
};

use bridge::{
    handle::{BackendHandle, FrontendReceiver}, quit::QuitCoordinator}
;
use gpui::*;
use gpui_component::{
    Root, StyledExt, WindowExt, notification::{Notification, NotificationType}
};
use indexmap::IndexMap;
use parking_lot::RwLock;

use crate::{
    entity::{
        DataEntities, PanicMessages, account::AccountEntries, instance::InstanceEntries, metadata::FrontendMetadata
    }, interface_config::InterfaceConfig, processor::Processor, root::{LauncherRoot, LauncherRootGlobal}
};

pub mod aurora_ui;
pub mod component;
pub mod data_asset_loader;
pub mod entity;
pub mod game_output;
pub mod modals;
pub mod pages;
pub mod icon;
pub mod interface_config;
pub mod png_render_cache;
pub mod processor;
pub mod readiness;
pub mod root;
pub mod settings;
pub mod skin_renderer;
pub mod skin_thumbnail_cache;
pub mod ui;

#[derive(rust_embed::RustEmbed)]
#[folder = "../../assets"]
#[include = "icons/**/*.svg"]
#[include = "images/aurora.svg"]
#[include = "images/**/*.png"]
#[include = "images/**/*.jpg"]
#[include = "fonts/**/*.ttf"]
#[include = "fonts/fira-sans/OFL.txt"]
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }

        Self::get(path)
            .map(|f| Some(f.data))
            .ok_or_else(|| anyhow::anyhow!("could not find asset at path \"{path}\""))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(Self::iter().filter_map(|p| p.starts_with(path).then(|| p.into())).collect())
    }
}

actions!([Quit, CloseWindow, OpenSettings, Forwards, Backwards, Confirm]);

static EXTRA_FONTS_LOADED: AtomicBool = AtomicBool::new(false);

/// Loads optional bundled fonts (`Inter`, `Minecraft`) on demand when selected or when
/// opening the font picker, avoiding unnecessary DirectWrite font-table memory at startup.
pub(crate) fn ensure_extra_fonts_loaded(cx: &App) {
    if EXTRA_FONTS_LOADED
        .compare_exchange(false, true, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let _ = cx.text_system().add_fonts(vec![
        Assets.load("fonts/inter/Inter-Regular.ttf").unwrap().unwrap(),
        Assets.load("fonts/minecraft.ttf").unwrap().unwrap(),
    ]);
}

pub fn start(
    launcher_dir: PathBuf,
    tokio_handle: tokio::runtime::Handle,
    panic_message: Arc<RwLock<Option<String>>>,
    deadlock_message: Arc<RwLock<Option<String>>>,
    backend_handle: BackendHandle,
    mut recv: FrontendReceiver,
    quit_coordinator: QuitCoordinator,
) {
    let http_client = Arc::new(reqwest_client::ReqwestClient::user_agent_with_handle(&*schema::USER_AGENT, tokio_handle).unwrap());

    gpui_platform::application().with_http_client(http_client).with_assets(Assets).run(move |cx: &mut App| {
        let _ = cx.text_system().add_fonts(vec![
            Assets.load("fonts/fira-sans/fira-sans-bold-italic.ttf").unwrap().unwrap(),
            Assets.load("fonts/fira-sans/fira-sans-bold.ttf").unwrap().unwrap(),
            Assets.load("fonts/fira-sans/fira-sans-medium-italic.ttf").unwrap().unwrap(),
            Assets.load("fonts/fira-sans/fira-sans-medium.ttf").unwrap().unwrap(),
            Assets.load("fonts/fira-sans/fira-sans-regular-italic.ttf").unwrap().unwrap(),
            Assets.load("fonts/fira-sans/fira-sans-regular.ttf").unwrap().unwrap(),
            Assets.load("fonts/fira-sans/fira-sans-semibold-italic.ttf").unwrap().unwrap(),
            Assets.load("fonts/fira-sans/fira-sans-semibold.ttf").unwrap().unwrap(),
            Assets.load("fonts/roboto-mono/RobotoMono-Regular.ttf").unwrap().unwrap(),
        ]);

        gpui_component::init(cx);
        cx.observe_keystrokes(|_, _, _| bridge::quit::mark_activity()).detach();
        InterfaceConfig::init(cx, launcher_dir.join("interface.json").into());

        t::set_lang(&InterfaceConfig::get(cx).language);
        backend_handle.send(bridge::message::MessageToBackend::ConfigureUpdates {
            manual: InterfaceConfig::get(cx).manual_updates,
            startup: true,
        });

        let theme_folder = launcher_dir.join("themes");
        if let Err(err) = aurora_ui::theme::ensure_theme_guide(&theme_folder) {
            log::warn!("Could not create the theme guide: {err}");
        }

        _ = gpui_component::ThemeRegistry::watch_dir(theme_folder.clone(), cx, move |cx| {
            InterfaceConfig::apply_theme(cx, true);
        });
        InterfaceConfig::apply_theme(cx, false);
        // gpui-component re-applies the plain base theme whenever the registry reloads (for example when the themes
        // folder changes). Registered after its observer, this puts Aurora's geometry and theme color back on top.
        cx.observe_global::<gpui_component::ThemeRegistry>(|cx| InterfaceConfig::apply_theme(cx, false)).detach();

        cx.set_quit_mode(QuitMode::Explicit);

        cx.on_app_quit(InterfaceConfig::force_save).detach();

        let main_window_hidden = Arc::new(AtomicBool::new(false));
        let quit_coordinator = Arc::new(quit_coordinator);

        cx.on_window_closed({
            let main_window_hidden = main_window_hidden.clone();
            let quit_coordinator = quit_coordinator.clone();
            move |cx, _window| {
                if main_window_hidden.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }

                let windows = cx.windows();

                let config = InterfaceConfig::get(cx);
                if config.quit_on_main_closed {
                    for window in &windows {
                        let is_main = window.read(cx, |window: Entity<Root>, cx| {
                            window.read(cx).view().clone().downcast::<LauncherRoot>().is_ok()
                        }).unwrap_or(false);
                        if is_main {
                            return;
                        }
                    }

                    for window in &windows {
                        _ = window.update(cx, |_, window, _| {
                            window.remove_window();
                        });
                    }
                }

                quit_coordinator.set_can_quit(windows.is_empty());
            }
        }).detach();

        cx.bind_keys([
            KeyBinding::new("secondary-q", Quit, None),
            KeyBinding::new("secondary-w", CloseWindow, None),
            KeyBinding::new("secondary-,", OpenSettings, None),
            KeyBinding::new("secondary-[", Backwards, None),
            KeyBinding::new("secondary-]", Forwards, None),
            KeyBinding::new("enter", Confirm, None),
        ]);

        cx.on_action(|_: &Quit, cx| {
            for window in cx.windows() {
                _ = window.update(cx, |_, window, _| {
                    window.remove_window();
                });
            }
        });

        cx.set_global(entity::GameplayActivity::default());
        cx.set_global(settings::CompetitivePreferences::new(backend_handle.clone()));
        cx.set_global(entity::JavaLaunchDefaults::default());
        DataEntities::init_globals(cx);
        let instances = cx.new(|_| InstanceEntries {
            entries: IndexMap::new(),
        });
        let metadata = cx.new(|_| FrontendMetadata::new(backend_handle.clone()));
        let accounts = cx.new(|_| AccountEntries::default());
        let data = DataEntities {
            instances,
            metadata,
            backend_handle,
            accounts,
            theme_folder: theme_folder.into(),
            launcher_dir: launcher_dir.clone().into(),
            panic_messages: Arc::new(PanicMessages {
                panic_message,
                deadlock_message,
            })
        };

        let mut processor = Processor::new(data.clone(), main_window_hidden, quit_coordinator);

        while let Some(message) = recv.try_recv() {
            processor.process(message, cx);
        }

        cx.spawn(async move |cx| {
            while let Some(message) = recv.recv().await {
                _ = cx.update(|cx| {
                    processor.process(message, cx);
                });
            }
        }).detach();
    });
}

/// GPUI drops its Windows window by revoking drag-and-drop and destroying the HWND.
/// Consume WM_CLOSE after asking GPUI to remove the window so DefWindowProc does not
/// destroy it first. This also follows the same shutdown path as hiding during play.
#[cfg(windows)]
pub(crate) fn handle_windows_close(window: &Window, cx: &App) {
    window.on_window_should_close(cx, |window, _| {
        window.remove_window();
        false
    });
}

pub fn open_main_window(data: &DataEntities, cx: &mut App) -> AnyWindowHandle {
    let config = InterfaceConfig::get(cx);

    let window_bounds = match config.main_window_bounds {
        interface_config::WindowBounds::Inherit => None,
        interface_config::WindowBounds::Windowed { x, y, w, h } => {
            Some(WindowBounds::Windowed(Bounds::new(Point::new(px(x), px(y)), Size::new(px(w), px(h)))))
        },
        interface_config::WindowBounds::Maximized { x, y, w, h } => {
            Some(WindowBounds::Maximized(Bounds::new(Point::new(px(x), px(y)), Size::new(px(w), px(h)))))
        },
        interface_config::WindowBounds::Fullscreen { x, y, w, h } => {
            Some(WindowBounds::Fullscreen(Bounds::new(Point::new(px(x), px(y)), Size::new(px(w), px(h)))))
        },
    };

    let use_custom_titlebar = !config.use_os_titlebar;
    crate::root::set_should_render_custom_titlebar(use_custom_titlebar);
    let handle = cx.open_window(
        WindowOptions {
            app_id: Some("AuroraLauncher".into()),
            window_min_size: Some(size(px(480.0), px(270.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("Aurora Launcher".into()),
                appears_transparent: use_custom_titlebar,
                ..Default::default()
            }),
            app_owns_titlebar_drag: use_custom_titlebar,
            window_bounds,
            window_decorations: Some(if use_custom_titlebar { WindowDecorations::Client } else { WindowDecorations::Server }),
            ..Default::default()
        },
        |window, cx| {
            #[cfg(windows)]
            handle_windows_close(window, cx);
            let launcher_root = cx.new(|cx| {
                cx.observe_window_bounds(window, move |_, window, cx| {
                    let origin = window.bounds().origin;
                    let size = window.viewport_size();
                    let new_bounds = (
                        origin.x.to_f64() as f32, origin.y.to_f64() as f32,
                        size.width.to_f64() as f32, size.height.to_f64() as f32
                    );

                    let old_window_bounds = InterfaceConfig::get(cx).main_window_bounds.clone();
                    let old_bounds = match old_window_bounds {
                        interface_config::WindowBounds::Inherit => new_bounds,
                        interface_config::WindowBounds::Windowed { x, y, w, h } => (x, y, w, h),
                        interface_config::WindowBounds::Maximized { x, y, w, h } => (x, y, w, h),
                        interface_config::WindowBounds::Fullscreen { x, y, w, h } => (x, y, w, h),
                    };

                    let new_window_bounds = if window.is_fullscreen() {
                        interface_config::WindowBounds::Fullscreen {
                            x: old_bounds.0,
                            y: old_bounds.1,
                            w: old_bounds.2,
                            h: old_bounds.3
                        }
                    } else if window.is_maximized() {
                        interface_config::WindowBounds::Maximized {
                            x: old_bounds.0,
                            y: old_bounds.1,
                            w: old_bounds.2,
                            h: old_bounds.3
                        }
                    } else {
                        interface_config::WindowBounds::Windowed {
                            x: new_bounds.0,
                            y: new_bounds.1,
                            w: new_bounds.2,
                            h: new_bounds.3
                        }
                    };

                    if new_window_bounds != old_window_bounds {
                        InterfaceConfig::get_mut(cx).main_window_bounds = new_window_bounds;
                    }
                }).detach();

                LauncherRoot::new(&data, window, cx)
            });

            cx.set_global(LauncherRootGlobal {
                ui: launcher_root.read(cx).ui.downgrade(),
                instances: data.instances.clone(),
            });
            cx.new(|cx| Root::new(launcher_root, window, cx))
        },
    ).unwrap();

    cx.activate(true);

    handle.into()
}

pub(crate) fn is_valid_instance_name(name: &str) -> bool {
    is_single_component_path(name) &&
    sanitize_filename::is_sanitized_with_options(name, sanitize_filename::OptionsForCheck { windows: true, ..Default::default() })
}

pub(crate) fn is_single_component_path(path: &str) -> bool {
    let path = std::path::Path::new(path);
    let mut components = path.components().peekable();

    if let Some(first) = components.peek()
        && !matches!(first, std::path::Component::Normal(_))
    {
        return false;
    }

    components.count() == 1
}

pub(crate) fn get_unique_instance_name(original_name: &str, existing_names: &[&str]) -> String {
    if !existing_names.iter().any(|n| *n == original_name) {
        return original_name.to_string();
    }
    for i in 1..100 {
        let numbered = format!("{original_name} ({i})");
        if !existing_names.iter().any(|n| *n == &numbered) {
            return numbered;
        }
    }
    String::new()
}

#[inline]
pub(crate) fn labelled(label: impl Into<SharedString>, element: impl IntoElement) -> Div {
    gpui_component::v_flex().gap_0p5().child(div().text_sm().font_medium().child(label.into())).child(element)
}

pub(crate) fn open_folder(path: &Path, window: &mut Window, cx: &mut App) {
    let mut is_dir = path.is_dir();
    if !is_dir && !path.exists() {
        _ = std::fs::create_dir_all(path);
        is_dir = true;
    }
    if is_dir {
        if let Err(err) = open::that_detached(path) {
            let notification: Notification = (NotificationType::Error, SharedString::new(t::file_system::open_folder::error(err))).into();
            window.push_notification(notification.autohide(false), cx);
        }
    } else {
        let notification: Notification = (NotificationType::Error, t::file_system::open_folder::not_a_directory()).into();
        window.push_notification(notification.autohide(false), cx);
    }
}

pub fn format_downloads(downloads: u64) -> SharedString {
    if downloads >= 1_000_000_000 {
        t::instance::content::downloads::b((downloads / 10_000_000) as f64 / 100.0)
    } else if downloads >= 1_000_000 {
        t::instance::content::downloads::m((downloads / 10_000) as f64 / 100.0)
    } else if downloads >= 10_000 {
        t::instance::content::downloads::k((downloads / 10) as f64 / 100.0)
    } else {
        t::instance::content::downloads::n(downloads)
    }.into()
}
