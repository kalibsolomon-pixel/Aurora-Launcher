use std::rc::Rc;

use bridge::{
    handle::BackendHandle,
    message::{LauncherShortcutLocation, MessageToBackend},
};
use gpui::*;
use gpui_component::{
    Disableable, Sizable, WindowExt,
    button::Button,
    h_flex,
    notification::{Notification, NotificationType},
    select::{Select, SelectEvent},
    switch::Switch,
};

use crate::{
    component::named_dropdown::{DropdownName, NamedDropdown, NamedDropdownItem, SearchableNamedDropdown},
    entity::DataEntities,
    icon::PandoraIcon,
    interface_config::{InterfaceConfig, LiveGameOutputDisplay},
    settings::{SettingGroup, SettingItem, SettingItemWidget, SettingPage, SettingsRoot},
};

pub(super) fn create_page(data: &DataEntities, window: &mut Window, cx: &mut App) -> SettingPage {
    let backend_updates = data.backend_handle.clone();
    let backend_shortcuts = data.backend_handle.clone();

    SettingPage {
        title: t::settings::general,
        groups: vec![
            SettingGroup {
                title: None,
                items: vec![
                    SettingItem {
                        title: t::settings::general::general::language,
                        description: t::settings::general::general::language_desc,
                        widget: create_language_dropdown(window, cx),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::general::general::quick_delete_mods,
                        description: t::settings::general::general::quick_delete_mods_desc,
                        widget: SettingItemWidget::Switch(|cfg| cfg.quick_delete_mods, |cfg, val| cfg.quick_delete_mods = val),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::general::general::quick_delete_instance,
                        description: t::settings::general::general::quick_delete_instance_desc,
                        widget: SettingItemWidget::Switch(|cfg| cfg.quick_delete_instance, |cfg, val| cfg.quick_delete_instance = val),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::general::general::live_game_output_display,
                        description: t::settings::general::general::live_game_output_display_desc,
                        widget: create_live_game_output_dropdown(window, cx),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::aurora::launcher_updates,
                        description: t::aurora::launcher_updates_desc,
                        widget: SettingItemWidget::Any(Rc::new(move |window, cx| {
                            manual_update_check_button(&backend_updates, window, cx)
                        })),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::aurora::launcher_shortcuts,
                        description: t::aurora::launcher_shortcuts_desc,
                        widget: SettingItemWidget::Any(Rc::new(move |_, _| {
                            launcher_shortcuts_buttons(&backend_shortcuts)
                        })),
                        ..Default::default()
                    },
                ].into(),
                searched_items: None
            },
            SettingGroup {
                title: Some(t::settings::general::privacy),
                items: vec![
                    SettingItem {
                        title: t::settings::general::privacy::hide_usernames,
                        description: t::settings::general::privacy::hide_usernames_desc,
                        widget: SettingItemWidget::Switch(|cfg| cfg.hide_usernames, |cfg, val| cfg.hide_usernames = val),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::general::privacy::hide_skins,
                        description: t::settings::general::privacy::hide_skins_desc,
                        widget: SettingItemWidget::Switch(|cfg| cfg.hide_skins, |cfg, val| cfg.hide_skins = val),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::general::privacy::hide_server_addresses,
                        description: t::settings::general::privacy::hide_server_addresses_desc,
                        widget: SettingItemWidget::Switch(|cfg| cfg.hide_server_addresses, |cfg, val| cfg.hide_server_addresses = val),
                        ..Default::default()
                    },
                    // todo: Only hide when OBS is open
                ].into(),
                searched_items: None
            },
            SettingGroup {
                title: Some(t::aurora::discord_section),
                items: vec![
                    SettingItem {
                        title: t::aurora::discord_enabled,
                        description: t::aurora::discord_enabled_desc,
                        widget: SettingItemWidget::Backend(Rc::new(|backend, _, cx| {
                            Switch::new("discord-rpc-enabled")
                                .checked(backend.discord_rpc.enabled)
                                .on_click(cx.listener(|root, val, _, cx| {
                                    let Some(mut cfg) = root.backend_config().map(|b| b.discord_rpc.clone()) else {
                                        return;
                                    };
                                    if cfg.enabled != *val {
                                        cfg.enabled = *val;
                                        root.set_discord_rpc(cfg, cx);
                                    }
                                }))
                                .into_any_element()
                        })),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::aurora::discord_show_instance,
                        description: t::aurora::discord_show_instance_desc,
                        widget: SettingItemWidget::Backend(Rc::new(|backend, _, cx| {
                            Switch::new("discord-rpc-show-instance")
                                .checked(backend.discord_rpc.show_instance_name)
                                .disabled(!backend.discord_rpc.enabled)
                                .on_click(cx.listener(|root, val, _, cx| {
                                    let Some(mut cfg) = root.backend_config().map(|b| b.discord_rpc.clone()) else {
                                        return;
                                    };
                                    if cfg.show_instance_name != *val {
                                        cfg.show_instance_name = *val;
                                        root.set_discord_rpc(cfg, cx);
                                    }
                                }))
                                .into_any_element()
                        })),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::aurora::discord_show_version,
                        description: t::aurora::discord_show_version_desc,
                        widget: SettingItemWidget::Backend(Rc::new(|backend, _, cx| {
                            Switch::new("discord-rpc-show-version")
                                .checked(backend.discord_rpc.show_version)
                                .disabled(!backend.discord_rpc.enabled)
                                .on_click(cx.listener(|root, val, _, cx| {
                                    let Some(mut cfg) = root.backend_config().map(|b| b.discord_rpc.clone()) else {
                                        return;
                                    };
                                    if cfg.show_version != *val {
                                        cfg.show_version = *val;
                                        root.set_discord_rpc(cfg, cx);
                                    }
                                }))
                                .into_any_element()
                        })),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::aurora::discord_show_loader,
                        description: t::aurora::discord_show_loader_desc,
                        widget: SettingItemWidget::Backend(Rc::new(|backend, _, cx| {
                            Switch::new("discord-rpc-show-loader")
                                .checked(backend.discord_rpc.show_loader)
                                .disabled(!backend.discord_rpc.enabled)
                                .on_click(cx.listener(|root, val, _, cx| {
                                    let Some(mut cfg) = root.backend_config().map(|b| b.discord_rpc.clone()) else {
                                        return;
                                    };
                                    if cfg.show_loader != *val {
                                        cfg.show_loader = *val;
                                        root.set_discord_rpc(cfg, cx);
                                    }
                                }))
                                .into_any_element()
                        })),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::aurora::discord_show_elapsed,
                        description: t::aurora::discord_show_elapsed_desc,
                        widget: SettingItemWidget::Backend(Rc::new(|backend, _, cx| {
                            Switch::new("discord-rpc-show-elapsed")
                                .checked(backend.discord_rpc.show_elapsed_time)
                                .disabled(!backend.discord_rpc.enabled)
                                .on_click(cx.listener(|root, val, _, cx| {
                                    let Some(mut cfg) = root.backend_config().map(|b| b.discord_rpc.clone()) else {
                                        return;
                                    };
                                    if cfg.show_elapsed_time != *val {
                                        cfg.show_elapsed_time = *val;
                                        root.set_discord_rpc(cfg, cx);
                                    }
                                }))
                                .into_any_element()
                        })),
                        ..Default::default()
                    },
                ].into(),
                searched_items: None
            }
        ].into(),
        searched_groups: None
    }
}

fn create_language_dropdown(window: &mut Window, cx: &mut App) -> SettingItemWidget {
    let languages = std::iter::once(NamedDropdownItem {
            name: DropdownName::Translated(t::settings::general::general::language::system),
            item: SharedString::new_static("system")
        })
        .chain(t::languages().into_iter().map(|(id, name)| NamedDropdownItem {
            name: DropdownName::Literal(SharedString::new_static(*name)),
            item: SharedString::new_static(*id)
        }))
        .collect();

    let initial = match &InterfaceConfig::get(cx).language {
        t::Language::System => "system".into(),
        t::Language::Code(code) => code.into(),
    };
    let dropdown = SearchableNamedDropdown::create_and_select(languages, initial, window, cx);

    cx.subscribe(&dropdown, |_, event: &SelectEvent<_>, cx| {
        let SelectEvent::Confirm(Some(value)) = event else {
            return
        };
        let language = match &**value {
            "system" => t::Language::System,
            lang => t::Language::Code(lang.into())
        };
        t::set_lang(&language);
        InterfaceConfig::get_mut(cx).language = language;
        cx.refresh_windows();
    }).detach();

    SettingItemWidget::Any(Rc::new(move |_, _| {
        Select::new(&dropdown).menu_width(px(200.0)).search_placeholder(t::common::search()).into_any_element()
    }))
}

fn create_live_game_output_dropdown(window: &mut Window, cx: &mut App) -> SettingItemWidget {
    let options = vec![
        NamedDropdownItem {
            name: DropdownName::translated(t::settings::general::general::live_game_output_display::tab_on_instance_page),
            item: LiveGameOutputDisplay::TabOnInstancePage,
        },
        NamedDropdownItem {
            name: DropdownName::translated(t::settings::general::general::live_game_output_display::separate_window),
            item: LiveGameOutputDisplay::SeparateWindow,
        },
        NamedDropdownItem {
            name: DropdownName::translated(t::settings::general::general::live_game_output_display::hidden),
            item: LiveGameOutputDisplay::Hidden,
        },
    ];

    let initial = InterfaceConfig::get(cx).live_game_output_display;
    let dropdown = NamedDropdown::create_and_select(options, initial, window, cx);

    cx.subscribe(&dropdown, |_, event: &SelectEvent<_>, cx| {
        let SelectEvent::Confirm(Some(value)) = event else {
            return
        };
        InterfaceConfig::get_mut(cx).live_game_output_display = *value;
        cx.refresh_windows();
    }).detach();

    SettingItemWidget::Any(Rc::new(move |_, _| {
        Select::new(&dropdown).menu_width(px(200.0)).into_any_element()
    }))
}

fn manual_update_check_button(
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut Context<SettingsRoot>,
) -> AnyElement {
    let checking_state = window.use_keyed_state("aurora-manual-update-checking", cx, |_, _| false);
    let checking = *checking_state.read(cx);
    let backend = backend_handle.clone();
    let checking_entity = checking_state.clone();

    Button::new("manual-launcher-update-check")
        .small()
        .icon(PandoraIcon::RefreshCcw)
        .label(if checking {
            t::aurora::checking_for_updates()
        } else {
            t::aurora::check_for_updates()
        })
        .disabled(checking)
        .on_click(move |_, window, cx| {
            checking_entity.update(cx, |v, cx| {
                *v = true;
                cx.notify();
            });
            let (tx, rx) = tokio::sync::oneshot::channel();
            backend.send(MessageToBackend::CheckForLauncherUpdate { channel: tx });
            let backend_for_prompt = backend.clone();
            let checking_done = checking_entity.clone();
            window
                .spawn(cx, async move |cx| {
                    let result = rx.await;
                    _ = cx.update(|window, cx| {
                        checking_done.update(cx, |v, cx| {
                            *v = false;
                            cx.notify();
                        });
                        match result {
                            Ok(Ok(Some(update))) => {
                                crate::modals::update_prompt::open_update_prompt(
                                    update,
                                    backend_for_prompt.clone(),
                                    window,
                                    cx,
                                );
                            },
                            Ok(Ok(None)) => {
                                let note: Notification = (
                                    NotificationType::Info,
                                    SharedString::from(t::aurora::launcher_up_to_date()),
                                )
                                    .into();
                                window.push_notification(note.autohide(true), cx);
                            },
                            Ok(Err(err)) => {
                                let note: Notification = (
                                    NotificationType::Warning,
                                    SharedString::from(err.to_string()),
                                )
                                    .into();
                                window.push_notification(note.autohide(true), cx);
                            },
                            Err(_) => {},
                        }
                    });
                })
                .detach();
        })
        .into_any_element()
}

fn launcher_shortcuts_buttons(backend_handle: &BackendHandle) -> AnyElement {
    let make_button = |id: &'static str, label: &'static str, location: LauncherShortcutLocation| {
        let backend = backend_handle.clone();
        Button::new(id)
            .small()
            .icon(PandoraIcon::ExternalLink)
            .label(label)
            .on_click(move |_, window, cx| {
                let (tx, rx) = tokio::sync::oneshot::channel();
                backend.send(MessageToBackend::CreateLauncherShortcut {
                    location,
                    channel: tx,
                });
                window
                    .spawn(cx, async move |cx| {
                        let result = rx.await;
                        _ = cx.update(|window, cx| match result {
                            Ok(Ok(_path)) => {
                                let note: Notification = (
                                    NotificationType::Success,
                                    SharedString::from(t::aurora::shortcut_created()),
                                )
                                    .into();
                                window.push_notification(note.autohide(true), cx);
                            },
                            Ok(Err(err)) => {
                                let note: Notification = (
                                    NotificationType::Warning,
                                    SharedString::from(err.to_string()),
                                )
                                    .into();
                                window.push_notification(note.autohide(true), cx);
                            },
                            Err(_) => {},
                        });
                    })
                    .detach();
            })
    };

    h_flex()
        .gap_2()
        .flex_wrap()
        .child(make_button(
            "create-desktop-shortcut",
            t::aurora::shortcut_desktop(),
            LauncherShortcutLocation::Desktop,
        ))
        .child(make_button(
            "create-start-menu-shortcut",
            t::aurora::shortcut_start_menu(),
            LauncherShortcutLocation::StartMenu,
        ))
        .into_any_element()
}
