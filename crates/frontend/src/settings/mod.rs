use std::{path::Path, rc::Rc, sync::Arc};

use bridge::{handle::BackendHandle, message::MessageToBackend};
use gpui::{*, prelude::*};
use gpui_component::{ActiveTheme, Root, WindowExt, h_flex, input::{Input, InputEvent, InputState}, notification::{Notification, NotificationType}, scroll::{ScrollableElement, WheelScroll}, separator::Separator, spinner::Spinner, switch::Switch, v_flex};
use schema::{
    backend_config::{BackendConfig, DiscordRichPresenceConfig, ProxyConfig},
    instance::{InstanceJvmBinaryConfiguration, InstanceJvmFlagsConfiguration, InstanceMemoryConfiguration},
};

use crate::{aurora_ui::{components, tokens::{SPACE_1, SPACE_2, SPACE_3, SPACE_4}}, component::{generic_title_bar::TitleBar, resize_panel::{ResizePanel, ResizePanelState}}, entity::DataEntities, icon::PandoraIcon, interface_config::InterfaceConfig};

mod general;
mod gameplay;
pub(crate) use gameplay::{CompetitivePreferences, download_panel};
mod appearance;
mod network;
mod java;
mod storage;

fn settings_field(control: impl IntoElement + gpui_component::FocusableExt) -> AnyElement {
    // This column clips overflow. Keep the accent border without an outer, clipped halo.
    div()
        .w(crate::aurora_ui::tokens::SETTINGS_FIELD)
        .max_w_full()
        .child(control.focus_ring(false))
        .into_any_element()
}

struct SettingsRoot {
    settings: Settings,
    search_state: Entity<InputState>,
    group_list_state: ListState,
    group_page: Option<usize>,
    group_wheel: WheelScroll,
    use_custom_titlebar: bool,
    sidebar_state: ResizePanelState,
    backend_handle: BackendHandle,
    get_configuration_task: Option<Task<()>>,
    actual_backend_config: Option<BackendConfig>,
    temp_backend_config: Option<BackendConfig>,
    on_receive_backend_config: OnReceiveBackendConfig,
    _select_file_task: Task<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OnReceiveBackendConfig {
    DoNothing,
    ClearTemp,
    RequestAgainThenClearTemp,
}

impl SettingsRoot {
    fn backend_config(&self) -> Option<&BackendConfig> {
        self.temp_backend_config.as_ref()
            .or(self.actual_backend_config.as_ref())
    }

    pub fn set_proxy_settings(&mut self, proxy_settings: ProxyConfig, cx: &mut Context<Self>) {
        if self.actual_backend_config.is_some() {
            self.on_receive_backend_config = if self.temp_backend_config.is_some() {
                OnReceiveBackendConfig::RequestAgainThenClearTemp
            } else {
                OnReceiveBackendConfig::ClearTemp
            };
            let pending = self.temp_backend_config.get_or_insert_with(|| self.actual_backend_config.clone().unwrap());
            pending.proxy = proxy_settings.clone();
        }

        self.backend_handle.send(MessageToBackend::SetProxyConfiguration {
            config: proxy_settings,
        });

        self.update_backend_configuration(cx);
    }

    pub fn set_discord_rpc(&mut self, config: DiscordRichPresenceConfig, cx: &mut Context<Self>) {
        if self.actual_backend_config.is_some() {
            self.on_receive_backend_config = if self.temp_backend_config.is_some() {
                OnReceiveBackendConfig::RequestAgainThenClearTemp
            } else {
                OnReceiveBackendConfig::ClearTemp
            };
            let pending = self.temp_backend_config.get_or_insert_with(|| self.actual_backend_config.clone().unwrap());
            pending.discord_rpc = config.clone();
        }

        self.backend_handle.send(MessageToBackend::SetDiscordRichPresence {
            config,
        });

        self.update_backend_configuration(cx);
    }

    pub fn set_launch_defaults(
        &mut self,
        memory: Option<InstanceMemoryConfiguration>,
        jvm_flags: Option<InstanceJvmFlagsConfiguration>,
        jvm_binary: Option<InstanceJvmBinaryConfiguration>,
        cx: &mut Context<Self>,
    ) {
        if self.actual_backend_config.is_some() {
            self.on_receive_backend_config = if self.temp_backend_config.is_some() {
                OnReceiveBackendConfig::RequestAgainThenClearTemp
            } else {
                OnReceiveBackendConfig::ClearTemp
            };
            let pending = self.temp_backend_config.get_or_insert_with(|| self.actual_backend_config.clone().unwrap());
            pending.memory = memory.clone();
            pending.jvm_flags = jvm_flags.clone();
            pending.jvm_binary = jvm_binary.clone();
        }

        self.backend_handle.send(MessageToBackend::SetLaunchDefaults {
            memory,
            jvm_flags,
            jvm_binary,
        });

        self.update_backend_configuration(cx);
    }

    pub fn select_file(
        &mut self,
        message: &'static str,
        handle: impl FnOnce(&mut Self, Option<Arc<Path>>, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(message.into()),
        });

        let this_entity = cx.entity();
        self._select_file_task = window.spawn(cx, async move |cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            _ = cx.update_window_entity(&this_entity, move |this, window, cx| {
                match result {
                    Ok(Some(paths)) => {
                        (handle)(this, paths.first().map(|v| v.as_path().into()), cx);
                        cx.notify();
                    },
                    Ok(None) => {},
                    Err(error) => {
                        let error = format!("{}", error);
                        let notification = Notification::new()
                            .autohide(false)
                            .with_type(NotificationType::Error)
                            .title(error);
                        window.push_notification(notification, cx);
                    },
                }
            });
        });
    }

    pub fn update_backend_configuration(&mut self, cx: &mut Context<Self>) {
        if self.get_configuration_task.is_some() {
            return;
        }

        let (send, recv) = tokio::sync::oneshot::channel();
        self.get_configuration_task = Some(cx.spawn(async move |page, cx| {
            let config: BackendConfig = recv.await.unwrap_or_default();
            _ = page.update(cx, move |settings, cx| {
                settings.actual_backend_config = Some(config);
                settings.get_configuration_task = None;

                match settings.on_receive_backend_config {
                    OnReceiveBackendConfig::DoNothing => {},
                    OnReceiveBackendConfig::ClearTemp => {
                        settings.temp_backend_config = None;
                        settings.on_receive_backend_config = OnReceiveBackendConfig::DoNothing;
                    },
                    OnReceiveBackendConfig::RequestAgainThenClearTemp => {
                        settings.update_backend_configuration(cx);
                        settings.on_receive_backend_config = OnReceiveBackendConfig::ClearTemp;
                    },
                }

                cx.notify();
            });
        }));

        self.backend_handle.send(MessageToBackend::GetBackendConfiguration {
            channel: send,
        });
    }
}

impl Render for SettingsRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let release = option_env!("PANDORA_RELEASE_VERSION");
        let version = release.map_or_else(|| t::aurora::settings_dev_build().to_string(), |version| version.to_string());
        let version_string = if let Some(git_rev) = option_env!("GIT_REVISION") {
            SharedString::new(format!("{version} \u{b7} {git_rev}"))
        } else {
            version.into()
        };
        let version_icon = if release.is_none() {
            PandoraIcon::GitBranch
        } else {
            PandoraIcon::Rocket
        };

        let sidebar = v_flex()
            .size_full()
            .pt(crate::aurora_ui::tokens::SPACE_4)
            .pb(SPACE_3)
            .pl(SPACE_3)
            .when(cfg!(target_os = "macos"), |this| this.pt_8())
            .gap_3()
            .child(
                h_flex()
                    .gap(SPACE_3)
                    .pl(SPACE_1)
                    .pr(SPACE_3)
                    .items_center()
                    .child(crate::ui::aurora_mark().size(crate::aurora_ui::tokens::ICON_SIDEBAR))
                    .child(
                        div().text_lg().font_weight(FontWeight::SEMIBOLD).child(t::aurora::settings_window_title()),
                    ),
            )
            .child(
                h_flex()
                    .id("return-to-launcher")
                    .gap(SPACE_2)
                    .text_sm()
                    .text_color(cx.theme().link)
                    .cursor_pointer()
                    .child(PandoraIcon::ArrowLeft)
                    .child(t::aurora::back_to_launcher())
                    .on_click(|_, window, _| window.remove_window()),
            )
            .child(div().pr(SPACE_3).child(Input::new(&self.search_state).prefix(PandoraIcon::Search).w_full()))
            .child(v_flex()
                .flex_1()
                .min_h_0()
                .gap(SPACE_1)
                .pr(SPACE_3)
                .text_color(cx.theme().muted_foreground)
                .children(self.render_sidebar_items(cx))
                .overflow_y_scrollbar())
            .child(components::groove())
            .child(
                h_flex()
                    .text_sm()
                    .gap_2()
                    .pr(SPACE_3)
                    .text_color(cx.theme().muted_foreground)
                    .child(version_icon.clone())
                    .child(div().min_w_0().child(version_string)),
            );

        let left_content = if let Some(selected_page) = self.settings.selected_page {
            vec![div().text_2xl().font_weight(FontWeight::SEMIBOLD).child((self.settings.pages[selected_page].title)()).into_any_element()]
        } else {
            vec![]
        };

        let content = v_flex()
            .size_full()
            .child(TitleBar {
                left_content,
                right_content: vec![],
                content_only: !self.use_custom_titlebar,
            })
            .child(self.render_page(window, cx));

        div()
            .size_full()
            .relative()
            .child(ResizePanel::new(&self.sidebar_state, sidebar, content))
            .when(self.use_custom_titlebar, |this| this.child(crate::root::window_frame(window, cx)))
    }
}

impl SettingsRoot {
    pub fn render_sidebar_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (pages, mut page_elements) = if let Some(searched) = &self.settings.searched_pages {
            (itertools::Either::Left(searched.iter().copied()), Vec::with_capacity(searched.len()))
        } else {
            (itertools::Either::Right(0..self.settings.pages.len()), Vec::with_capacity(self.settings.pages.len()))
        };

        for page_ix in pages {
            let page = &self.settings.pages[page_ix];

            let selected = self.settings.selected_page == Some(page_ix);
            let page_element = components::selectable(selected, cx)
                .flex()
                .flex_none()
                .items_center()
                .id(("page_item", page_ix))
                .px(SPACE_3)
                .h(crate::aurora_ui::tokens::CONTROL_MD + SPACE_2)
                .w_full()
                .when(selected, |row| row.font_weight(FontWeight::SEMIBOLD))
                .text_sm()
                .overflow_x_hidden()
                .child(h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(SPACE_2)
                    .child(div().flex_none().size(crate::aurora_ui::tokens::ICON_INLINE).child(symbols::icon(
                        Some(page.symbol),
                        if selected { cx.theme().link } else { cx.theme().muted_foreground },
                    )))
                    .child(div().flex_1().min_w_0().child((page.title)())))
                .on_click(cx.listener(move |root, _, _, cx| {
                    root.settings.selected_page = Some(page_ix);
                    InterfaceConfig::get_mut(cx).settings_page = Some(root.settings.pages[page_ix].id.into());
                    root.settings.selected_group = None;
                    root.settings.deferred_scroll_to_group = false;
                    cx.notify();
                }));

            let page_open = self.settings.selected_page == Some(page_ix) || page.searched_groups.is_some();
            if page.groups.len() > 1 && page_open {
                let (groups, mut group_elements) = if let Some(searched) = &page.searched_groups {
                    (itertools::Either::Left(searched.iter().copied()), Vec::with_capacity(searched.len()))
                } else {
                    (itertools::Either::Right(0..page.groups.len()), Vec::with_capacity(page.groups.len()))
                };

                let top = if self.group_page == Some(page_ix) && self.group_list_state.item_count() > 0 {
                    self.group_list_state.logical_scroll_top().item_ix
                } else {
                    0
                };
                let active_group = self.settings.selected_group.unwrap_or_else(|| {
                    page.searched_groups.as_ref().and_then(|indices| indices.get(top)).copied().unwrap_or(top)
                });
                for group_ix in groups {
                    let group = &page.groups[group_ix];

                    let Some(title) = group.title else {
                        continue;
                    };

                    let active = selected && active_group == group_ix;
                    let mut group_element = div()
                        .id(("group_item", page_ix * 100 + group_ix))
                        .relative()
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(cx.theme().radius)
                                .bg(cx.theme().primary.opacity(0.08))
                                .with_spring("group-highlight", crate::aurora_ui::motion::highlight(active), |face, amount| {
                                    face.opacity(amount)
                                }),
                        )
                        .px(SPACE_2)
                        .py(SPACE_1)
                        .w_full()
                        .rounded(cx.theme().radius)
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .overflow_x_hidden()
                        .hover(|this| {
                            this.bg(cx.theme().sidebar_accent.opacity(0.8))
                                .text_color(cx.theme().sidebar_accent_foreground)
                        })
                        .child((title)())
                        .on_mouse_down_out(cx.listener(|root, _, _, cx| {
                            root.settings.selected_group = None;
                            root.settings.deferred_scroll_to_group = false;
                            cx.notify();
                        }))
                        .on_click(cx.listener(move |root, _, _, cx| {
                            root.settings.selected_page = Some(page_ix);
                            InterfaceConfig::get_mut(cx).settings_page = Some(root.settings.pages[page_ix].id.into());
                            root.settings.selected_group = Some(group_ix);
                            root.settings.deferred_scroll_to_group = true;
                            cx.notify();
                        }));

                    if active {
                        group_element = group_element.text_color(cx.theme().link).font_weight(FontWeight::SEMIBOLD);
                    }

                    group_elements.push(group_element.into_any());
                }

                let combined = v_flex()
                    .flex_none()
                    .w_full()
                    .child(page_element)
                    .child(h_flex()
                        .w_full()
                        .child(Separator::vertical().mx_2())
                        .child(v_flex().flex_1().min_w_0().children(group_elements))
                    );

                page_elements.push(combined.into_any());
            } else {
                page_elements.push(page_element.into_any());
            }
        }

        page_elements
    }

    pub fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let opacity = crate::aurora_ui::motion::reveal(&self.settings.selected_page, window, cx);
        let Some(page_ix) = self.settings.selected_page else {
            return div().size_full().p_3().text_lg().child(t::common::no_results()).into_any();
        };

        let page = self.settings.pages[page_ix].clone();

        let group_count = page.searched_groups.as_ref().map(|g| g.len())
            .unwrap_or(page.groups.len());
        if self.group_page != Some(page_ix) || self.group_list_state.item_count() != group_count {
            self.group_wheel.cancel();
            self.group_page = Some(page_ix);
            self.group_list_state.reset(group_count);
        }
        if self.settings.deferred_scroll_to_group {
            self.settings.deferred_scroll_to_group = false;
            if let Some(group) = self.settings.selected_group {
                let index = match &page.searched_groups {
                    Some(groups) => groups.iter().position(|&g| g == group),
                    None => Some(group),
                };
                if let Some(item_ix) = index.filter(|&ix| ix < group_count) {
                    self.group_wheel.cancel();
                    self.group_list_state.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
                }
            }
        }
        let selected_group = self.settings.selected_group;

        let entity = cx.entity();
        let groups = list(self.group_list_state.clone(), move |list_ix, window, cx| {
            let is_last_group = list_ix + 1 == group_count;
            let mut group_ix = list_ix;
            cx.update_entity(&entity, |root, cx| {
                if let Some(searched) = &page.searched_groups {
                    group_ix = searched[group_ix];
                }
                let group = &page.groups[group_ix];

                let (items, mut item_elements) = if let Some(searched) = &group.searched_items {
                    (itertools::Either::Left(searched.iter().copied()), Vec::with_capacity(searched.len()))
                } else {
                    (itertools::Either::Right(0..group.items.len()), Vec::with_capacity(group.items.len()))
                };

                let mut has_backend_missing = false;

                let show_advanced = group.searched_items.is_some() || InterfaceConfig::get(cx).show_advanced_customization;
                for item_ix in items {
                    let item = &group.items[item_ix];
                    if item.advanced && !show_advanced {
                        continue;
                    }

                    let mut inactive = item
                        .active_when
                        .zip(root.backend_config())
                        .is_some_and(|(active, backend)| !active(backend));
                    let mut dependent = item.active_when.is_some();
                    let widget = match &item.widget {
                        SettingItemWidget::None => {
                            continue;
                        },
                        SettingItemWidget::Switch(get, set) => {
                            let value = (get)(InterfaceConfig::get(cx));
                            let set = *set;
                            Switch::new(("switch-element", page_ix * 10000 + group_ix * 100 + item_ix))
                                .accessibility_label((item.title)())
                                .checked(value)
                                .on_click(move |value, _, cx| {
                                    (set)(InterfaceConfig::get_mut(cx), *value);
                                    cx.refresh_windows();
                                })
                                .into_any_element()
                        },
                        SettingItemWidget::Integer { get, set, min, max } => {
                            let mut initialized = false;
                            let state = window.use_keyed_state(
                                ("integer-element", page_ix * 10000 + group_ix * 100 + item_ix),
                                cx,
                                |window, cx| {
                                    initialized = true;
                                    let mut state = InputState::new(window, cx);
                                    if let Some(min) = min {
                                        state = state.min(*min as f64);
                                    }
                                    if let Some(max) = max {
                                        state = state.max(*max as f64);
                                    }
                                    let value = (get)(cx);
                                    state.set_value(format!("{}", value), window, cx);
                                    state
                                }
                            );
                            if initialized {
                                let get = *get;
                                let set = *set;
                                let min = *min;
                                let max = *max;
                                cx.subscribe_in(&state, window, move |_, entity, event: &InputEvent, window, cx| {
                                    if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                                        return;
                                    }

                                    let value = entity.read(cx).value();

                                    if let Ok(val) = value.parse::<f64>() {
                                        let mut val = val.round() as i32;
                                        if let Some(min) = min {
                                            val = val.max(min);
                                        }
                                        if let Some(max) = max {
                                            val = val.min(max);
                                        }
                                        (set)(val, cx);
                                    }

                                    let new_value = format!("{}", (get)(cx));
                                    if new_value != value {
                                        entity.update(cx, |input, cx| {
                                            input.set_value(new_value, window, cx);
                                        });
                                    }
                                }).detach();
                            }
                            gpui_component::input::NumberInput::new(&state).w(crate::aurora_ui::tokens::SETTINGS_FIELD).max_w_full().into_any_element()
                        },
                        SettingItemWidget::Backend(func) => {
                            let Some(backend_config) = root.backend_config() else {
                                has_backend_missing = true;
                                continue;
                            };

                            (func)(backend_config, window, cx)
                        },
                        SettingItemWidget::Competitive(requires_mode, func) => {
                            let Some(config) = cx.global::<CompetitivePreferences>().current() else {
                                has_backend_missing = true;
                                continue;
                            };
                            dependent = *requires_mode;
                            inactive = dependent && !config.enabled;
                            (func)(config, window, cx)
                        },
                        SettingItemWidget::Any(func) => (func)(window, cx),
                        SettingItemWidget::FullWidth(func) => {
                            item_elements.push(
                                v_flex().gap(SPACE_2).w_full()
                                    .child(div().text_sm().text_color(cx.theme().muted_foreground).child((item.description)()))
                                    .child((func)(window, cx)),
                            );
                            continue;
                        },
                    };

                    let indent_level = if item.indent > 0 {
                        item.indent
                    } else if dependent {
                        1
                    } else {
                        0
                    };
                    // Let the color controls move below their label before the tracks or presets clip.
                    let wrap_controls = page.id == "appearance" && !item.advanced;
                    let color_editor = wrap_controls && item.align_top;
                    let label = v_flex()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap(SPACE_2)
                                .child(div().font_weight(FontWeight::MEDIUM).child((item.title)()))
                                .when(wrap_controls && group_ix == 0 && !color_editor, |title| {
                                    title.child(components::chip(appearance::preset_name(cx), true, cx))
                                }),
                        )
                        .child(div().text_sm().text_color(cx.theme().muted_foreground).child((item.description)()));
                    let (label, widget) = if color_editor {
                        let editor = label.gap(SPACE_1).child(div().pt(SPACE_2).child(widget));
                        (appearance::accent_preview(cx), editor.into_any_element())
                    } else {
                        (label, widget)
                    };
                    let item_element = h_flex()
                        .when(wrap_controls, |row| row.flex_wrap())
                        .justify_between()
                        .when_else(item.align_top, |row| row.items_start(), |row| row.items_center())
                        .gap(SPACE_4)
                        .w_full()
                        .py(SPACE_2)
                        .pr(SPACE_2)
                        .when(inactive, |row| row.opacity(0.78))
                        // Settings that depend on a switch sit indented under it (two steps for nested dependencies).
                        .when(indent_level > 0, |row| row.pl(crate::aurora_ui::tokens::SPACE_6 * indent_level as f32))
                        .child(label.when_else(wrap_controls,
                            |label| label.flex_grow(1.0).flex_basis(rems(14.0)).min_w_0(),
                            |label| label.flex_1().min_w_0()))
                        .child(h_flex()
                            .when_else(wrap_controls, |control| control.max_w_full(), |control| control.max_w(relative(0.55)))
                            .min_w_0()
                            .overflow_x_hidden()
                            .justify_end()
                            .child(widget));

                    item_elements.push(item_element);
                }

                // Rows separated by grooves, with their own vertical padding.
                let mut rows = Vec::with_capacity(item_elements.len() * 2);
                for (index, element) in item_elements.into_iter().enumerate() {
                    if index > 0 {
                        rows.push(components::groove());
                    }
                    rows.push(element);
                }
                let mut items = components::card(cx)
                    .flex()
                    .flex_col()
                    .w_full()
                    .py(SPACE_1)
                    .when(has_backend_missing, |this| {
                        this.child(h_flex().gap_1().py(SPACE_3).child(t::settings::loading()).child(Spinner::new()))
                    });

                let bottom_pad = if is_last_group { crate::aurora_ui::tokens::SPACE_6 } else { SPACE_2 };
                if let Some(title) = group.title {
                    items = items.child(components::card_title((title)(), cx)
                        .py(SPACE_2)
                        .when(selected_group == Some(group_ix), Styled::underline));
                }
                v_flex()
                    .on_scroll_wheel(root.group_wheel.listener(&root.group_list_state, cx.entity_id(), px(20.)))
                    .w_full()
                    .px(crate::aurora_ui::tokens::SPACE_6)
                    .pt(SPACE_3)
                    .pb(bottom_pad)
                    .child(items.children(rows))
                    .into_any_element()
            })
        });
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .opacity(opacity)
            .child(groups.size_full())
            .vertical_scrollbar(&self.group_list_state)
            .into_any_element()
    }

    pub fn on_search(&mut self, entity: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        if let InputEvent::Change = event {
            self.group_page = None;
            self.settings.search(&*entity.read(cx).value());
        }
    }
}

#[derive(Default, Clone)]
enum SettingItemWidget {
    #[default]
    None,
    Switch(fn(&InterfaceConfig) -> bool, fn(&mut InterfaceConfig, bool)),
    Integer {
        get: fn(&App) -> i32,
        set: fn(i32, &mut App),
        min: Option<i32>,
        max: Option<i32>,
    },
    Backend(Rc<dyn Fn(&BackendConfig, &mut Window, &mut Context<SettingsRoot>) -> AnyElement>),
    Competitive(
        bool,
        Rc<dyn Fn(schema::backend_config::CompetitiveConfig, &mut Window, &mut Context<SettingsRoot>) -> AnyElement>,
    ),
    Any(Rc<dyn Fn(&mut Window, &mut Context<SettingsRoot>) -> AnyElement>),
    FullWidth(Rc<dyn Fn(&mut Window, &mut Context<SettingsRoot>) -> AnyElement>),
}

struct SettingItem {
    title: fn() -> &'static str,
    description: fn() -> &'static str,
    widget: SettingItemWidget,
    /// Shown only while the Customization page's Advanced section is expanded, or when a search matches it.
    advanced: bool,
    /// The switch this setting depends on; while it is off, the whole row is dimmed so it reads as not in use.
    active_when: Option<fn(&BackendConfig) -> bool>,
    /// Explicit nesting depth for dependent rows (0 derives 1 when `active_when` is set).
    indent: u8,
    /// Align label and control to the top of the row (for tall controls like the HSV picker).
    align_top: bool,
    casefolded_title: Option<String>,
    casefolded_description: Option<String>,
}

impl Clone for SettingItem {
    fn clone(&self) -> Self {
        Self {
            title: self.title.clone(),
            description: self.description.clone(),
            widget: self.widget.clone(),
            advanced: self.advanced,
            active_when: self.active_when,
            indent: self.indent,
            align_top: self.align_top,
            casefolded_title: None,
            casefolded_description: None
        }
    }
}

impl Default for SettingItem {
    fn default() -> Self {
        Self {
            title: || "",
            description: || "",
            widget: SettingItemWidget::default(),
            advanced: false,
            active_when: None,
            indent: 0,
            align_top: false,
            casefolded_title: None,
            casefolded_description: None
        }
    }
}

impl SettingItem {
    pub fn matches_search(&self, query: &str) -> bool {
        if let Some(casefolded_title) = &self.casefolded_title && casefolded_title.contains(query) {
            return true;
        }
        if let Some(casefolded_description) = &self.casefolded_description && casefolded_description.contains(query) {
            return true;
        }
        false
    }
}

#[derive(Clone)]
struct SettingGroup {
    title: Option<fn() -> &'static str>,
    items: Rc<[SettingItem]>,
    searched_items: Option<Rc<[usize]>>,
}

impl SettingGroup {
    pub fn reset_search(&mut self) {
        self.searched_items = None;
    }

    pub fn refine_search(&mut self, query: &str) -> bool {
        debug_assert!(!query.is_empty());

        let Some(previous) = &self.searched_items else {
            return self.search(query);
        };

        let mut searched = previous.to_vec();
        searched.retain(|index| self.items[*index].matches_search(query));
        let any_matches = !searched.is_empty();
        self.searched_items = Some(searched.into());
        any_matches
    }

    pub fn search(&mut self, query: &str) -> bool {
        if query.is_empty() {
            self.searched_items = None;
            return true;
        }

        let mut searched = Vec::new();
        for (index, group) in self.items.iter().enumerate() {
            if group.matches_search(query) {
                searched.push(index);
            }
        }
        let any_matches = !searched.is_empty();
        if searched.len() == self.items.len() {
            self.searched_items = None;
        } else {
            self.searched_items = Some(searched.into());
        }
        any_matches
    }
}

#[derive(Clone)]
struct SettingPage {
    id: &'static str,
    title: fn() -> &'static str,
    /// The Material Symbol shown beside the title in the sidebar.
    symbol: &'static str,
    groups: Rc<[SettingGroup]>,
    searched_groups: Option<Rc<[usize]>>,
}

impl SettingPage {
    pub fn reset_search(&mut self) {
        let groups = Rc::make_mut(&mut self.groups);
        for group in groups {
            group.reset_search();
        }
        self.searched_groups = None;
    }

    pub fn refine_search(&mut self, query: &str) -> bool {
        debug_assert!(!query.is_empty());

        let Some(previous) = &self.searched_groups else {
            return self.search(query);
        };

        let groups = Rc::make_mut(&mut self.groups);

        let mut searched = previous.to_vec();
        searched.retain(|index| groups[*index].refine_search(query));
        let any_matches = !searched.is_empty();
        self.searched_groups = Some(searched.into());
        any_matches
    }

    pub fn search(&mut self, query: &str) -> bool {
        debug_assert!(!query.is_empty());

        let groups = Rc::make_mut(&mut self.groups);

        let mut searched = Vec::new();
        for (index, group) in groups.iter_mut().enumerate() {
            if group.search(query) {
                searched.push(index);
            }
        }
        let any_matches = !searched.is_empty();
        if searched.len() == self.groups.len() {
            self.searched_groups = None;
        } else {
            self.searched_groups = Some(searched.into());
        }
        any_matches
    }
}

struct Settings {
    pages: Box<[SettingPage]>,
    selected_page: Option<usize>,
    selected_group: Option<usize>,
    deferred_scroll_to_group: bool,
    searched_pages: Option<Vec<usize>>,
    last_language_id: Option<u8>,
    last_query: Option<String>,
}

impl Settings {
    pub fn search(&mut self, query: &str) {
        self.selected_group = None;
        self.deferred_scroll_to_group = false;

        if query.is_empty() {
            for page in &mut self.pages {
                page.reset_search();
            }
            self.last_query = None;
            self.searched_pages = None;
            if self.selected_page.is_none() {
                self.selected_page = Some(0);
            }
            return;
        }

        let lang_id = t::get_current_lang_id();

        if self.last_language_id != Some(lang_id) {
            self.last_language_id = Some(lang_id);

            for page in &mut self.pages {
                let groups = Rc::make_mut(&mut page.groups);
                for group in groups {
                    let items = Rc::make_mut(&mut group.items);
                    for item in items {
                        item.casefolded_title = Some(casefold::simple_fold((item.title)().to_string()));
                        item.casefolded_description = Some(casefold::simple_fold((item.description)().to_string()));
                    }
                }
            }
        }

        let query = casefold::simple_fold(query.to_string());

        let searched = if let Some(searched) = &mut self.searched_pages && let Some(last_query) = &self.last_query && query.contains(last_query) {
            searched.retain(|index| self.pages[*index].refine_search(&*query));
            searched
        } else {
            let searched = self.searched_pages.get_or_insert_default();
            searched.clear();

            for (index, page) in self.pages.iter_mut().enumerate() {
                if page.search(&*query) {
                    searched.push(index);
                }
            }
            searched
        };

        // Update selected page
        if searched.is_empty() {
            self.selected_page = None;
        } else if let Some(old_selected) = self.selected_page {
            if !searched.contains(&old_selected) {
                self.selected_page = Some(searched.first().copied().unwrap());
            }
        } else {
            self.selected_page = Some(searched.first().copied().unwrap());
        }

        // Set last query
        self.last_query = Some(query);
    }
}

pub fn open_settings_window(main_window: &Window, data: &DataEntities, cx: &mut App) {
    open_settings_window_at(main_window, data, None, cx);
}

/// Opens the Settings window, on `page` (an index into the sidebar's pages) when given.
pub fn open_settings_window_at(main_window: &Window, data: &DataEntities, page: Option<usize>, cx: &mut App) {
    let existing = cx.windows().into_iter().find_map(|w| {
        let root = w.downcast::<Root>()?;
        if !root.read(cx).ok()?.view().clone().downcast::<SettingsRoot>().is_ok() {
            return None;
        }
        Some(root)
    });
    if let Some(existing) = existing {
        _ = existing.update(cx, |_, window, _| window.activate_window());
        return;
    }

    let use_custom_titlebar = crate::root::should_render_custom_titlebar();
    let display = main_window.display(cx);
    let display_id = display.as_ref().map(|d| d.id());
    // Roomy enough to read a whole settings page: three quarters of the display, within comfortable bounds.
    let window_size = match &display {
        Some(display) => {
            let area = display.bounds().size;
            size(
                (area.width * 0.75).clamp(px(960.0), px(1220.0)).min(area.width),
                (area.height * 0.8).clamp(px(640.0), px(800.0)).min(area.height),
            )
        },
        None => size(px(1200.0), px(800.0)),
    };
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(t::settings::title().into()),
            appears_transparent: use_custom_titlebar,
            ..Default::default()
        }),
        app_owns_titlebar_drag: use_custom_titlebar,
        window_decorations: Some(if use_custom_titlebar { WindowDecorations::Client } else { WindowDecorations::Server }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display_id, window_size, cx))),
        window_min_size: Some(size(px(640.0), px(400.0))),
        ..Default::default()
    };
    _ = cx.open_window(options, |window, cx| {
        #[cfg(windows)]
        crate::handle_windows_close(window, cx);
        let settings_root = cx.new(|cx| {
            let sidebar_state = ResizePanelState::new(px(crate::ui::MIN_SIDEBAR_WIDTH), px(180.0), px(320.0));

            let search_state = cx.new(|cx| {
                InputState::new(window, cx).placeholder(t::common::search())
            });

            cx.subscribe(&search_state, SettingsRoot::on_search).detach();

            let mut settings = create_settings(data, window, cx);
            if let Some(page) = page.filter(|page| *page < settings.pages.len()) {
                settings.selected_page = Some(page);
            }
            let mut root = SettingsRoot {
                settings,
                search_state,
                use_custom_titlebar,
                sidebar_state,
                group_list_state: ListState::new(0, ListAlignment::Top, px(100.)).measure_all(),
                group_page: None,
                group_wheel: WheelScroll::default(),
                backend_handle: data.backend_handle.clone(),
                get_configuration_task: None,
                actual_backend_config: None,
                temp_backend_config: None,
                on_receive_backend_config: OnReceiveBackendConfig::DoNothing,
                _select_file_task: Task::ready(()),
            };

            root.update_backend_configuration(cx);

            root
        });
        cx.new(|cx| Root::new(settings_root, window, cx))
    });
}

fn create_settings(data: &DataEntities, window: &mut Window, cx: &mut App) -> Settings {
    let pages = vec![
        general::create_page(data, window, cx),
        appearance::create_page(data, window, cx),
        gameplay::create_page(cx),
        java::create_page(),
        network::create_page(),
        storage::create_page(data, cx),
    ]
    .into_boxed_slice();
    let selected_page = InterfaceConfig::get(cx)
        .settings_page
        .as_deref()
        .and_then(|id| pages.iter().position(|page| page.id == id))
        .unwrap_or(0);
    Settings {
        pages,
        selected_page: Some(selected_page),
        selected_group: None,
        deferred_scroll_to_group: false,
        searched_pages: None,
        last_language_id: None,
        last_query: None,
    }
}
