use std::sync::Arc;

use bridge::{message::{AccountCapesResult, AccountSkinResult, MessageToBackend, UrlOrFile}, modal_action::ModalAction};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Icon, Selectable, Sizable, WindowExt, button::{Button, ButtonVariants}, h_flex, input::{Input, InputState}, notification::{Notification, NotificationType}, popover::Popover, scroll::ScrollableElement, skeleton::Skeleton, spinner::Spinner, v_flex}
;
use once_cell::sync::Lazy;
use rustc_hash::FxHashMap;
use schema::{minecraft_profile::{SkinState, SkinVariant}, unique_bytes::UniqueBytes};
use uuid::Uuid;
use crate::aurora_ui::tokens::{CARD_RADIUS, CONTROL_SM, SKIN_TILE, SKIN_TEXTURE, SPACE_1, SPACE_2, SPACE_3};
use crate::{
    component::{player_model_widget::PlayerModelWidget, shrinking_text::ShrinkingText}, data_asset_loader::DataAssetLoader, entity::{DataEntities, account::AccountExt}, icon::PandoraIcon, interface_config::InterfaceConfig, pages::page::Page, png_render_cache::ImageTransformation, skin_thumbnail_cache::SkinThumbnailCache,
};

pub struct SkinsPage {
    account_skins: FxHashMap<Uuid, AccountSkinResult>,
    account_capes: FxHashMap<Uuid, AccountCapesResult>,
    pending_login: Option<ModalAction>,
    applying_to_account: Option<Uuid>,
    request_account_skin: Option<Task<()>>,
    selected_skin: UniqueBytes,
    selected_cape: Option<(Uuid, Arc<str>)>,
    active_cape: Option<(Uuid, Arc<str>)>,
    pending_apply_cape: bool,
    player_model_widget: Entity<PlayerModelWidget>,
    skin_download_popover_open: bool,
    skin_download_input: Entity<InputState>,
    copy_skin_popover_open: bool,
    copy_skin_input: Entity<InputState>,
    add_from_file_task: Task<()>,
    favourites_only: bool,
    library_source: Option<Arc<[UniqueBytes]>>,
    active_source: Option<(UniqueBytes, SkinVariant)>,
    skin_entries: Vec<SkinListEntry>,
    skin_order: Option<Vec<usize>>,
    _skin_list_task: Task<()>,
    data: DataEntities,
    skin_thumbnail_cache: Entity<SkinThumbnailCache>,
}

struct SkinListEntry {
    active: bool,
    skin: UniqueBytes,
    variant: SkinVariant,
    key: String,
}

static DEFAULT_SKIN: Lazy<UniqueBytes> = Lazy::new(|| UniqueBytes::new(include_bytes!("../../../../assets/images/default_skin.png")));

impl SkinsPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut App) -> Self {
        Self {
            account_skins: FxHashMap::default(),
            account_capes: FxHashMap::default(),
            pending_login: None,
            applying_to_account: None,
            request_account_skin: None,
            selected_skin: DEFAULT_SKIN.clone(),
            selected_cape: None,
            active_cape: None,
            pending_apply_cape: false,
            player_model_widget: cx.new(|cx| PlayerModelWidget::new(cx, DEFAULT_SKIN.clone())),
            skin_download_popover_open: false,
            skin_download_input: cx.new(|cx| InputState::new(window, cx)),
            copy_skin_popover_open: false,
            copy_skin_input: cx.new(|cx| InputState::new(window, cx)),
            add_from_file_task: Task::ready(()),
            favourites_only: InterfaceConfig::get(cx).skins_favourites_only,
            library_source: None,
            active_source: None,
            skin_entries: Vec::new(),
            skin_order: None,
            _skin_list_task: Task::ready(()),
            data: data.clone(),
            skin_thumbnail_cache: SkinThumbnailCache::new(cx),
        }
    }

    fn update_skin_entries(
        &mut self,
        library: Option<Arc<[UniqueBytes]>>,
        active: Option<(UniqueBytes, SkinVariant)>,
        cx: &mut Context<Self>,
    ) {
        let same_library = match (&self.library_source, &library) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if same_library && self.active_source == active {
            return;
        }
        self.library_source = library.clone();
        self.active_source = active.clone();
        self.skin_entries.clear();
        self.skin_order = None;
        let task = cx.background_spawn(async move {
            let mut entries = Vec::new();
            if let Some((skin, variant)) = &active {
                entries.push(SkinListEntry { active: true, skin: skin.clone(), variant: *variant, key: skin_key(skin) });
            }
            if let Some(library) = library {
                for skin in library.iter() {
                    if active.as_ref().is_some_and(|(active, _)| active == skin) {
                        continue;
                    }
                    entries.push(SkinListEntry {
                        active: false,
                        skin: skin.clone(),
                        variant: crate::skin_renderer::determine_skin_variant(skin).unwrap_or(SkinVariant::Classic),
                        key: skin_key(skin),
                    });
                }
            }
            entries
        });
        self._skin_list_task = cx.spawn(async move |this, cx| {
            let entries = task.await;
            _ = this.update(cx, |this, cx| {
                this.skin_entries = entries;
                this.skin_order = None;
                cx.notify();
            });
        });
    }

    fn update_skin_order(&mut self, cx: &App) {
        if self.skin_order.is_some() {
            return;
        }
        let config = InterfaceConfig::get(cx);
        let mut preferred = Vec::new();
        let mut other = Vec::new();
        let mut push = |index| {
            let entry: &SkinListEntry = &self.skin_entries[index];
            let favourite = config.is_skin_favourite(&entry.key);
            if entry.active && (!self.favourites_only || favourite) {
                preferred.insert(0, index);
            } else if favourite {
                preferred.push(index);
            } else if !self.favourites_only {
                other.push(index);
            }
        };
        let indices = 0..self.skin_entries.len();
        if config.skin_list_sort_desc {
            indices.rev().for_each(&mut push);
        } else {
            indices.for_each(push);
        }
        preferred.extend(other);
        self.skin_order = Some(preferred);
    }

    fn can_request_account_skin(&self) -> bool {
        if self.request_account_skin.is_some() {
            return false;
        }
        !self.has_pending_login()
    }

    fn select_skin(&mut self, skin: UniqueBytes, variant: SkinVariant, cx: &mut Context<Self>) {
        self.selected_skin = skin.clone();
        self.player_model_widget.update(cx, |widget, cx| {
            widget.set_skin(cx, skin, variant);
        });
    }

    fn select_cape(&mut self, id: Uuid, url: Arc<str>) {
        self.selected_cape = Some((id, url));
        self.pending_apply_cape = true;
    }

    fn select_no_cape(&mut self, cx: &mut Context<Self>) {
        self.selected_cape = None;
        self.pending_apply_cape = false;
        self.player_model_widget.update(cx, |widget, cx| {
            widget.set_cape(cx, None);
        });
    }

    fn request_account_skin(&mut self, uuid: Uuid, cx: &mut Context<Self>) {
        self.pending_login = None;

        let (send, recv) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::GetAccountSkin {
            account: uuid,
            result: send
        });
        let (send2, recv2) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::GetAccountCapes {
            account: uuid,
            result: send2
        });

        self.request_account_skin = Some(cx.spawn(async move |page, cx| {
            let skin_result = recv.await;
            let capes_result = recv2.await;

            let _ = page.update(cx, move |page, cx| {
                // Handle skin result
                let mut new_skin = None;
                if let Ok(skin_result) = skin_result {
                    if let AccountSkinResult::Success { skin, variant } = &skin_result {
                        if let Some(skin) = skin.clone() {
                            page.selected_skin = skin.clone();
                            new_skin = Some((skin, *variant));
                        }
                    }
                    page.account_skins.insert(uuid, skin_result);
                }

                // Handle cape result
                page.active_cape = None;
                page.selected_cape = None;
                page.pending_apply_cape = false;
                if let Ok(capes_result) = capes_result {
                    if let AccountCapesResult::Success { capes } = &capes_result {
                        for cape in capes {
                            if cape.state == SkinState::Active {
                                page.active_cape = Some((cape.id, cape.url.clone()));
                                page.selected_cape = page.active_cape.clone();
                                page.pending_apply_cape = true;
                                break;
                            }
                        }
                    }
                    page.account_capes.insert(uuid, capes_result);
                }

                // Update model widget
                page.player_model_widget.update(cx, |widget, cx| {
                    if let Some((skin, variant)) = new_skin {
                        widget.set_skin_and_cape(cx, skin, variant, None);
                    } else {
                        widget.set_cape(cx, None);
                    }
                });
                page.applying_to_account = None;
                page.request_account_skin = None;
                cx.notify();
            });
        }));
    }

    fn has_pending_login(&self) -> bool {
        if let Some(pending_login) = &self.pending_login {
            !pending_login.get_finished_at().is_some() && !pending_login.has_requested_cancel()
        } else {
            false
        }
    }

    fn prompt_add_from_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t::skins::select_skin().into()),
        });

        let entity = cx.entity();
        self.add_from_file_task = window.spawn(cx, async move |cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            _ = cx.update_window_entity(&entity, move |this, window, cx| match result {
                Ok(Some(paths)) => {
                    for path in paths {
                        this.data.backend_handle.send(MessageToBackend::AddToSkinLibrary {
                            source: UrlOrFile::File { path },
                        });
                    }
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
            });
        });
    }
}

impl Page for SkinsPage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for SkinsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let secondary = theme.secondary;
        let secondary_hover = theme.secondary_hover;
        let radius = CARD_RADIUS;
        let outline = theme.list_active_border;
        let list_active = theme.list_active;
        let secondary_skeleton = theme.secondary_foreground.opacity(0.5);

        if self.pending_apply_cape && let Some((_, cape_url)) = &self.selected_cape {
            let uri: SharedUri = SharedString::new(cape_url.clone()).into();
            let bytes = window.use_asset::<DataAssetLoader>(&Resource::Uri(uri), cx).flatten();
            if let Some(bytes) = bytes {
                self.player_model_widget.update(cx, |widget, cx| {
                    widget.set_cape(cx, Some(bytes));
                });
                self.pending_apply_cape = false;
            }
        }

        let mut library = v_flex()
            .flex_1()
            .min_w_0()
            .w_full()
            .content_start()
            .items_start();

        let mut active_skin = None;
        let mut active_skin_variant = None;
        let controls;

        if let Some(account) = &self.data.accounts.read(cx).selected_account {
            let uuid = account.uuid;
            let username = account.username(InterfaceConfig::get(cx).hide_usernames);
            if account.offline {
                controls = t::skins::no_offline().into_any_element();
            } else if self.applying_to_account == Some(uuid) {
                if let Some(AccountSkinResult::Success { skin, variant }) = self.account_skins.get(&uuid) {
                    active_skin = skin.clone();
                    active_skin_variant = Some(*variant);
                }

                controls = h_flex()
                    .gap_2()
                    .child(Button::new("reset-changes")
                        .label(t::aurora::skins_discard())
                        .disabled(true))
                    .child(Button::new("apply-changes")
                        .flex_1()
                        .label(t::common::apply_changes())
                        .primary()
                        .icon(Spinner::new())
                        .loading(true))
                    .into_any_element();
            } else {
                match self.account_skins.get(&uuid) {
                    Some(AccountSkinResult::Success { skin, variant }) => {
                        active_skin = skin.clone();
                        active_skin_variant = Some(*variant);
                        let selected_variant = self.player_model_widget.read(cx).get_variant();
                        let can_apply_changes = if let Some(skin) = skin {
                            *skin != self.selected_skin
                                || *variant != selected_variant
                                || self.active_cape != self.selected_cape
                        } else {
                            self.active_cape != self.selected_cape
                        };
                        controls = h_flex()
                            .gap_2()
                            .when(!can_apply_changes, |row| row.invisible())
                            .child(Button::new("reset-changes")
                                .label(t::aurora::skins_discard())
                                .disabled(!can_apply_changes)
                                .on_click({
                                    let skin = skin.clone();
                                    let variant = *variant;
                                    cx.listener(move |page, _, _, cx| {
                                        if let Some((cape_id, cape_url)) = &page.active_cape {
                                            page.select_cape(*cape_id, cape_url.clone());
                                        } else {
                                            page.select_no_cape(cx);
                                        }

                                        if let Some(skin) = skin.clone() {
                                            page.select_skin(skin, variant, cx);
                                        }
                                        cx.notify();
                                    })
                                }))
                            .child(Button::new("apply-changes")
                                .flex_1()
                                .label(t::common::apply_changes())
                                .primary()
                                .disabled(!can_apply_changes)
                                .on_click({
                                    let skin = skin.clone();
                                    cx.listener(move |page, _, _, cx| {
                                        if let Some(skin) = &skin && skin != &page.selected_skin {
                                            page.data.backend_handle.send(MessageToBackend::SetAccountSkin {
                                                account: uuid,
                                                skin: page.selected_skin.clone(),
                                                variant: selected_variant
                                            });
                                        }
                                        if page.active_cape != page.selected_cape {
                                            page.data.backend_handle.send(MessageToBackend::SetAccountCape {
                                                account: uuid,
                                                cape: page.selected_cape.as_ref().map(|(id, _)| *id)
                                            });
                                        }
                                        page.applying_to_account = Some(uuid);
                                        page.request_account_skin(uuid, cx);
                                        cx.notify();
                                    })
                                }))
                            .into_any_element();
                    },
                    Some(AccountSkinResult::NeedsLogin) => {
                        controls = Button::new("login")
                            .label(t::skins::login_to_view_edit(&username))
                            .primary()
                            .on_click(cx.listener(move |page, _, window, cx| {
                                let modal_action = ModalAction::default();
                                page.pending_login = Some(modal_action.clone());
                                page.account_skins.remove(&uuid);
                                page.account_capes.remove(&uuid);

                                page.data.backend_handle.send(MessageToBackend::Login {
                                    account: uuid,
                                    modal_action: modal_action.clone(),
                                });

                                let title: SharedString = t::login::title().into();
                                crate::modals::generic::show_modal(window, cx, title, t::login::error().into(), modal_action);
                            })
                        ).into_any_element();
                    },
                    Some(AccountSkinResult::UnableToLoadSkin) => {
                        controls = t::skins::unable_to_load(&username).into_any_element();
                    },
                    None => {
                        if self.can_request_account_skin() {
                            self.request_account_skin(uuid, cx);
                        }
                        controls = t::skins::loading(&username).into_any_element();
                    }
                }
            }

            if let Some(AccountCapesResult::Success { capes }) = self.account_capes.get(&uuid) {
                if !capes.is_empty() {
                    if InterfaceConfig::get(cx).collapse_capes_in_skins_page {
                        library = library
                            .child(h_flex()
                                .id("toggle-capes")
                                .mb_4()
                                .gap(SPACE_1)
                                .cursor_pointer()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(PandoraIcon::ChevronRight)
                                .child(t::skins::capes())
                                .on_click(|_, _, cx| {
                                    InterfaceConfig::get_mut(cx).collapse_capes_in_skins_page = false;
                                })
                            )
                    } else {
                        const TRANSFORM: ImageTransformation = ImageTransformation::CropAndScale {
                            min_x: 1,
                            min_y: 1,
                            width: 10,
                            height: 16,
                            scale: 5
                        };

                        let cape_buttons = capes.iter().enumerate().map(|(i, cape)| {
                            let selected = self.selected_cape.as_ref().map(|(id, _)| *id) == Some(cape.id);
                            let active = self.active_cape.as_ref().map(|(id, _)| *id) == Some(cape.id);
                            let padding = if selected {
                                px(7.0)
                            } else {
                                px(8.0)
                            };
                            let button = v_flex()
                                .gap_1()
                                .w(px(156.0))
                                .min_w(px(156.0))
                                .h(px(144.0))
                                .min_h(px(144.0))
                                .max_h(px(144.0))
                                .text_base()
                                .id(("select-cape", i))
                                .rounded(radius)
                                .border_1().border_color(gpui::transparent_black())
                                .items_center()
                                .justify_center()
                                .py(padding)
                                .px(SPACE_3)
                                .when_else(selected, |this| {
                                    this.bg(list_active).border_color(outline)
                                }, |this| {
                                    this.bg(secondary)
                                        .hover(|style| style.bg(secondary_hover))
                                })
                                .when(active, |this| {
                                    this.child(Icon::new(PandoraIcon::Check).absolute().right(SPACE_1).bottom(SPACE_1))
                                })
                                .child(ShrinkingText::new(cape.alias.clone().into()))
                                .on_click({
                                    let cape_url = cape.url.clone();
                                    let uuid = cape.id;
                                    cx.listener(move |page, _, _, cx| {
                                        if page.selected_cape.as_ref().map(|(id, _)| *id) == Some(uuid) {
                                            page.select_no_cape(cx);
                                        } else {
                                            page.select_cape(uuid, cape_url.clone());
                                        }
                                        cx.notify();
                                    })
                                });

                            let uri: SharedUri = SharedString::new(cape.url.clone()).into();
                            let bytes = window.use_asset::<DataAssetLoader>(&Resource::Uri(uri), cx).flatten();
                            if let Some(bytes) = bytes {
                                let cape_img = crate::png_render_cache::render_with_transform(bytes, TRANSFORM,  cx);
                                button.child(cape_img)
                            } else {
                                button.child(div().w(px(50.0)).h(px(80.0)).bg(secondary_skeleton))
                            }
                        });

                        library = library
                            .child(h_flex()
                                .id("toggle-capes")
                                .mb_1()
                                .gap(SPACE_1)
                                .cursor_pointer()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(PandoraIcon::ChevronDown)
                                .child(t::skins::capes())
                                .on_click(|_, _, cx| {
                                    InterfaceConfig::get_mut(cx).collapse_capes_in_skins_page = true;
                                }))
                            .child(h_flex().w_full().mb_4().gap_2().flex_wrap().children(cape_buttons))
                    }
                }
            }
        } else {
            controls = t::skins::select_account().into_any_element();
        }

        let skin_library = self.data.use_skin_library(cx).cloned();
        self.update_skin_entries(
            skin_library.as_ref().map(|library| library.skins.clone()),
            active_skin.clone().zip(active_skin_variant),
            cx,
        );
        self.update_skin_order(cx);

        let skin_count = self.skin_order.as_ref().map_or(0, Vec::len);
        let skins_header = h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(SPACE_2)
            .mb(SPACE_2)
            .child(
                h_flex()
                    .mr(SPACE_2)
                    .gap(SPACE_2)
                    .items_baseline()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t::skins::title()))
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(skin_count.to_string())),
            )
            .child({
                let mut btn = Button::new("toggle-skin-favourites")
                    .icon(PandoraIcon::favourite(self.favourites_only, cx))
                    .label(t::aurora::servers_favourites_only())
                    .tooltip(t::aurora::skins_favourites_only())
                    .small()
                    .compact()
                    .selected(self.favourites_only)
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.favourites_only = !page.favourites_only;
                        InterfaceConfig::get_mut(cx).skins_favourites_only = page.favourites_only;
                        page.skin_order = None;
                        cx.notify();
                    }));
                if self.favourites_only {
                    btn = btn.primary();
                }
                btn
            })
            .child(Button::new("toggle-sort")
                .icon(if InterfaceConfig::get(cx).skin_list_sort_desc { PandoraIcon::SortDescending } else { PandoraIcon::SortAscending })
                .label(t::aurora::skins_sort_label())
                .tooltip(if InterfaceConfig::get(cx).skin_list_sort_desc { t::skins::sort::newest_first() } else { t::skins::sort::oldest_first() })
                .small()
                .compact()
                .on_click(cx.listener(|page, _, _, cx| {
                    InterfaceConfig::get_mut(cx).skin_list_sort_desc ^= true;
                    page.skin_order = None;
                    cx.notify();
                })))
            .child(Button::new("toggle-3d")
                .icon(if InterfaceConfig::get(cx).skin_list_show_3d { PandoraIcon::Image } else { PandoraIcon::Box })
                .label(if InterfaceConfig::get(cx).skin_list_show_3d { t::aurora::skins_view_2d() } else { t::aurora::skins_view_3d() })
                .tooltip(if InterfaceConfig::get(cx).skin_list_show_3d { t::skins::switch_view::texture() } else { t::skins::switch_view::model() })
                .small()
                .compact()
                .on_click(cx.listener(|_, _, _, cx| {
                    InterfaceConfig::get_mut(cx).skin_list_show_3d ^= true;
                    cx.notify();
                })))
            .child(Button::new("open-folder")
                .tooltip(t::skins::open_folder())
                .icon(PandoraIcon::FolderOpen)
                .label(t::aurora::skins_folder_short())
                .small()
                .compact()
                .when_some(skin_library.as_ref(), |this, skin_library| {
                    let folder = skin_library.folder.clone();
                    this.on_click(move |_, window, cx| {
                        crate::open_folder(&folder, window, cx);
                    })
                }));

        library = library
            .child(skins_header)
            .child(h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap(SPACE_2)
                .mb(SPACE_3)
                .child(Button::new("add-file")
                    .primary()
                    .label(t::skins::add_from_file())
                    .icon(PandoraIcon::File)
                    .small()
                    .compact()
                    .on_click(cx.listener(|page, _, window, cx| {
                        page.prompt_add_from_file(window, cx);
                    })))
                .child(Popover::new("copy-skin-popover")
                    .trigger(Button::new("copy-skin").label(t::skins::copy_from_player()).icon(PandoraIcon::User).small().compact())
                    .gap_2()
                    .w_full()
                    .items_start()
                    .child(Input::new(&self.copy_skin_input).w_128())
                    .open(self.copy_skin_popover_open)
                    .on_open_change({
                        let copy_skin_input = self.copy_skin_input.clone();
                        cx.listener(move |page, open, window, cx| {
                            if *open {
                                copy_skin_input.update(cx, |input, cx| {
                                    input.focus(window, cx);
                                });
                            }
                            page.copy_skin_popover_open = *open;
                        })
                    })
                    .child(Button::new("copy-skin-confirm")
                        .label(t::skins::copy())
                        .primary()
                        .on_click({
                            cx.listener(move |page, _, _, cx| {
                                let value = page.copy_skin_input.read(cx).value();
                                let username: Arc<str> = value.into();
                                if !username.trim().is_empty() {
                                    page.data.backend_handle.send(MessageToBackend::CopyPlayerSkin {
                                        username,
                                    });
                                }
                                page.copy_skin_popover_open = false;
                                cx.notify();
                            })
                        })))
                .child(Popover::new("add-url-popover")
                    .trigger(Button::new("add-url").label(t::skins::add_from_url()).icon(PandoraIcon::Link).small().compact())
                    .gap_2()
                    .w_full()
                    .items_start()
                    .child(Input::new(&self.skin_download_input).w_128())
                    .open(self.skin_download_popover_open)
                    .on_open_change({
                        let skin_download_input = self.skin_download_input.clone();
                        cx.listener(move |page, open, window, cx| {
                            if *open {
                                skin_download_input.update(cx, |input, cx| {
                                    input.focus(window, cx);
                                });
                            }
                            page.skin_download_popover_open = *open;
                        })
                    })
                    .child(Button::new("download-skin")
                        .label(t::skins::download())
                        .primary()
                        .on_click({
                            cx.listener(move |page, _, _, cx| {
                                let value = page.skin_download_input.read(cx).value();
                                let value: Arc<str> = value.into();
                                page.data.backend_handle.send(MessageToBackend::AddToSkinLibrary {
                                    source: UrlOrFile::Url { url: value }
                                });
                                page.skin_download_popover_open = false;
                                cx.notify();
                            })
                        }))))
            .child(h_flex().w_full().gap(SPACE_2).flex_wrap().children(self.skin_order.as_ref().unwrap().iter().copied().map(|i| {
                let SkinListEntry { active, skin, variant, key } = &self.skin_entries[i];
                let (active, variant) = (*active, *variant);
                let selected = self.selected_skin == *skin;
                let config = InterfaceConfig::get(cx);
                let is_fav = config.is_skin_favourite(key);
                let show_3d = config.skin_list_show_3d;
                let custom_name = config.skin_name(key).map(SharedString::from);

                let skin_child: AnyElement = if show_3d {
                    let thumbnail = self.skin_thumbnail_cache.update(cx, |cache, cx| {
                        cache.get_or_queue(&skin, variant, cx)
                    });
                    let thumb_w = rems(crate::skin_thumbnail_cache::THUMB_WIDTH as f32 / 16.0);
                    let thumb_h = rems(crate::skin_thumbnail_cache::THUMB_HEIGHT as f32 / 16.0);
                    if let Some(img) = thumbnail {
                        gpui::img(img)
                            .w(thumb_w)
                            .h(thumb_h)
                            .into_any_element()
                    } else {
                        Skeleton::new()
                            .w(thumb_w)
                            .h(thumb_h)
                            .bg(secondary_skeleton)
                            .into_any_element()
                    }
                } else {
                    crate::png_render_cache::render_with_transform(
                        skin.clone(),
                        ImageTransformation::ResizeToWidth { width: 128 },
                        cx,
                    ).w(SKIN_TEXTURE).into_any_element()
                };

                let badge_bg = hsla(0.0, 0.0, 0.05, 0.65);
                let fav_btn = div()
                    .absolute()
                    .right(SPACE_1)
                    .top(SPACE_1)
                    .bg(badge_bg)
                    .child(
                        Button::new(("fav-skin", i))
                            .selected(is_fav)
                            .icon(PandoraIcon::favourite(is_fav, cx))
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(if is_fav {
                                t::aurora::skins_favourite_remove()
                            } else {
                                t::aurora::skins_favourite_add()
                            })
                            .on_click({
                                let key = key.clone();
                                cx.listener(move |page, _, window, cx| {
                                    InterfaceConfig::get_mut(cx).toggle_skin_favourite(&key);
                                    page.skin_order = None;
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    cx.notify();
                                })
                            }),
                    );

                let rename_btn = div()
                    .absolute()
                    .left(SPACE_1)
                    .top(SPACE_1)
                    .bg(badge_bg)
                    .child(
                        Button::new(("rename-skin", i))
                            .icon(PandoraIcon::Pencil)
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(t::aurora::skins_rename())
                            .on_click({
                                let key = key.clone();
                                cx.listener(move |_, _, window, cx| {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    open_rename_skin_dialog(key.clone(), window, cx);
                                })
                            }),
                    );

                div()
                    .id(("select-skin", i))
                    .relative()
                    .text_base()
                    .p(SPACE_2)
                    .size(SKIN_TILE)
                    .rounded(radius)
                    .border_1().border_color(gpui::transparent_black())
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_else(selected, |this| {
                        this.bg(list_active).border_color(outline)
                    }, |this| {
                        this.bg(secondary)
                            .hover(|style| style.bg(secondary_hover))
                    })
                    .child(skin_child)
                    .child(rename_btn)
                    .child(fav_btn)
                    .when_some(custom_name, |this, name| {
                        this.child(
                            div()
                                .absolute()
                                .id("skin-custom-name")
                                .left(SPACE_1)
                                .right(CONTROL_SM + SPACE_2)
                                .bottom(SPACE_1)
                                .px(SPACE_1)
                                .bg(cx.theme().popover)
                                .text_xs()
                                .truncate()
                                .tooltip({
                                    let name = name.clone();
                                    move |window, cx| gpui_component::tooltip::Tooltip::new(name.clone()).build(window, cx)
                                })
                                .child(name),
                        )
                    })
                    .when_else(active, |this| {
                        this.child(
                            div()
                                .absolute()
                                .right(SPACE_1)
                                .bottom(SPACE_1)
                                .p(crate::aurora_ui::tokens::SPACE_HALF)
                                .bg(badge_bg)
                                .child(Icon::new(PandoraIcon::Check)),
                        )
                    }, |this| {
                        this.child(Button::new(("delete-skin", i))
                            .icon(PandoraIcon::Trash2)
                            .block_mouse_except_scroll()
                            .danger()
                            .outline()
                            .compact()
                            .absolute()
                            .small()
                            .right(SPACE_1)
                            .bottom(SPACE_1)
                            .on_click({
                                let skin = skin.clone();
                                let active_skin = active_skin.clone();
                                cx.listener(move |page, _, window, cx| {
                                    page.data.backend_handle.send(MessageToBackend::RemoveFromSkinLibrary {
                                        skin: skin.clone()
                                    });
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    if skin == page.selected_skin {
                                        if let Some(active_skin) = active_skin.clone() {
                                            page.select_skin(active_skin, active_skin_variant.unwrap_or(SkinVariant::Classic), cx);
                                        }
                                    }
                                })
                            })
                        )
                    })
                    .on_click({
                        let skin = skin.clone();
                        cx.listener(move |page, _, _, cx| {
                            page.select_skin(skin.clone(), variant, cx);
                        })
                    })
            }))
            .child(
                crate::aurora_ui::components::well(cx)
                    .id("drop-add-skin")
                    .size(SKIN_TILE)
                    .p(SPACE_3)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(SPACE_2)
                    .cursor_pointer()
                    .text_color(cx.theme().muted_foreground)
                    .hover(|style| style.bg(secondary_hover).text_color(cx.theme().foreground))
                    .child(Icon::new(PandoraIcon::Plus).size_6())
                    .child(div().text_xs().text_center().child(t::aurora::skins_drop_tile()))
                    .on_click(cx.listener(|page, _, window, cx| {
                        page.prompt_add_from_file(window, cx);
                    })),
            ));

        // The preview and the library each sit on a raised card.
        h_flex().size_full().p(SPACE_3)
            .gap(SPACE_3)
            .child(crate::aurora_ui::components::card(cx)
                .flex()
                .flex_col()
                .gap(SPACE_3)
                .h_full()
                .min_h_0()
                .child(self.player_model_widget.clone())
                .child(controls))
            .child(crate::aurora_ui::components::card(cx)
                .flex_1()
                .min_w_0()
                .h_full()
                .child(library
                .size_full()
                .overflow_y_scrollbar()
                .drag_over(|style, _: &ExternalPaths, _, cx| {
                    style.bg(cx.theme().accent.opacity(0.5))
                })
                .on_drop(cx.listener(|page, paths: &ExternalPaths, _window, _cx| {
                    for path in paths.paths() {
                        page.data.backend_handle.send(MessageToBackend::AddToSkinLibrary {
                            source: UrlOrFile::File { path: path.clone() }
                        });
                    }
                }))))
            .overflow_hidden()
    }
}

/// Deterministic 128-bit FNV-1a key for skin bytes so favourites and custom names persist across restarts.
fn skin_key(bytes: &UniqueBytes) -> String {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    let slice: &[u8] = bytes;
    for &b in slice {
        hash ^= b as u128;
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    format!("{hash:032x}")
}

fn open_rename_skin_dialog(key: String, window: &mut Window, cx: &mut App) {
    let current = InterfaceConfig::get(cx).skin_name(&key).unwrap_or("").to_owned();
    let input_state = cx.new(|cx| {
        let mut state = InputState::new(window, cx)
            .placeholder(t::aurora::skins_rename_placeholder())
            .clean_on_escape();
        state.set_value(current, window, cx);
        state
    });

    window.open_dialog(cx, move |dialog, _, _| {
        let input_state = input_state.clone();
        let save_input = input_state.clone();
        let save_key = key.clone();
        dialog
            .overlay_closable(true)
            .title(t::aurora::skins_rename())
            .child(Input::new(&input_state).small())
            .footer(
                h_flex()
                    .gap_2()
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("cancel-rename-skin")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("save-rename-skin")
                            .primary()
                            .label(t::aurora::sync_save())
                            .on_click(move |_, window, cx| {
                                let raw = save_input.read(cx).value().to_string();
                                InterfaceConfig::get_mut(cx).set_skin_name(&save_key, Some(raw));
                                cx.refresh_windows();
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
