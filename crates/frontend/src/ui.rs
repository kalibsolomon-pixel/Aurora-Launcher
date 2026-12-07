use std::{collections::VecDeque, sync::Arc};

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, InteractiveElementExt, WindowExt, h_flex, notification::{Notification, NotificationType}, scroll::ScrollableElement, tooltip::Tooltip, v_flex
};
use rustc_hash::FxHashMap;
use schema::pandora_update::UpdatePrompt;
use serde::{Deserialize, Serialize};

use crate::{
    component::{generic_title_bar::TitleBarState, main_title_bar::MainTitleBar, page_path::PagePath, resize_panel::{ResizePanel, ResizePanelState}}, entity::{
        DataEntities, account::AccountExt, instance::{InstanceAddedEvent, InstanceEntries, InstanceEntry, InstanceModifiedEvent, InstanceMovedToTopEvent, InstanceRemovedEvent}
    }, icon::PandoraIcon, interface_config::InterfaceConfig, pages::{curseforge_page::CurseforgeSearchPage, import::ImportPage, instance::instance_page::InstancePage, instances_page::InstancesPage, modrinth_page::ModrinthSearchPage, modrinth_project_page::ModrinthProjectPage, page::Page, home::HomePage, skins_page::SkinsPage, syncing_page::SyncingPage}, png_render_cache,
};

pub struct LauncherUI {
    data: DataEntities,
    page: LauncherPage,
    pub update: Option<UpdatePrompt>,
    sidebar_state: ResizePanelState,
    recent_instances: heapless::Vec<InstanceEntry, 3>,
    instance_names: FxHashMap<bridge::instance::InstanceID, SharedString>,
    page_history_backwards: VecDeque<(PageType, Arc<[PageType]>)>,
    page_history_forwards: Vec<(PageType, Arc<[PageType]>)>,
    previous_pages: FxHashMap<PageType, LauncherPage>,
    pending_page: Option<(PageType, Arc<[PageType]>)>,
    _instance_added_subscription: Subscription,
    _instance_modified_subscription: Subscription,
    _instance_removed_subscription: Subscription,
    _instance_moved_to_top_subscription: Subscription,
}

pub const ICONIZED_SIDEBAR_WIDTH: f32 = 64.0;
pub const MIN_SIDEBAR_WIDTH: f32 = 240.0;
pub const MAX_SIDEBAR_WIDTH: f32 = 320.0;

#[derive(Default, Clone, Debug, PartialEq, Eq, Deserialize, Serialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum PageType {
    #[default]
    #[serde(alias = "quickplay")]
    Home,
    Instances,
    Skins,
    Modrinth {
        installing_for: Option<SharedString>,
    },
    Curseforge {
        installing_for: Option<SharedString>,
    },
    Import,
    Syncing,
    ModrinthProject {
        project_id: SharedString,
        project_title: SharedString,
        install_for: Option<SharedString>,
    },
    InstancePage {
        name: SharedString,
    },
}

impl PageType {
    pub fn title(&self, _data: &DataEntities, _cx: &App) -> SharedString {
        match self {
            PageType::Home => t::aurora::home().into(),
            PageType::Instances => t::instance::title().into(),
            PageType::Skins => t::skins::title().into(),
            PageType::Modrinth { installing_for } => {
                if installing_for.is_some() {
                    t::instance::content::install::from_modrinth().into()
                } else {
                    modrinth_label().into()
                }
            },
            PageType::Curseforge { installing_for } => {
                if installing_for.is_some() {
                    t::instance::content::install::from_curseforge().into()
                } else {
                    t::curseforge::name().into()
                }
            },
            PageType::Import => t::import::label().into(),
            PageType::Syncing => t::instance::sync::label().into(),
            PageType::ModrinthProject { project_title, .. } => project_title.clone(),
            // The instance's header shows its version and loader, so the title is just its name.
            PageType::InstancePage { name } => name.clone(),
        }
    }
}

#[derive(Clone)]
pub enum LauncherPage {
    Home(Entity<HomePage>),
    Instances(Entity<InstancesPage>),
    Skins(Entity<SkinsPage>),
    Modrinth(Entity<ModrinthSearchPage>),
    Curseforge(Entity<CurseforgeSearchPage>),
    Import(Entity<ImportPage>),
    Syncing(Entity<SyncingPage>),
    ModrinthProject(Entity<ModrinthProjectPage>),
    InstancePage(Entity<InstancePage>),
}

impl LauncherPage {
    fn render(self, ui: &LauncherUI, window: &mut Window, cx: &mut App) -> impl IntoElement {
        fn process(entity: Entity<impl Page>, window: &mut Window, cx: &mut App) -> (bool, AnyElement, AnyElement) {
            entity.update(cx, |page, cx| {
                (page.scrollable(cx), page.controls(window, cx).into_any_element(), page.render(window, cx).into_any_element())
            })
        }

        let (scrollable, controls, page) = match self {
            LauncherPage::Home(entity) => process(entity, window, cx),
            LauncherPage::Instances(entity) => process(entity, window, cx),
            LauncherPage::Skins(entity) => process(entity, window, cx),
            LauncherPage::Modrinth(entity) => process(entity, window, cx),
            LauncherPage::Curseforge(entity) => process(entity, window, cx),
            LauncherPage::Import(entity) => process(entity, window, cx),
            LauncherPage::Syncing(entity) => process(entity, window, cx),
            LauncherPage::ModrinthProject(entity) => process(entity, window, cx),
            LauncherPage::InstancePage(entity) => process(entity, window, cx),
        };

        let config = InterfaceConfig::get(cx);
        let page_path = PagePath::new(ui.data.clone(), config.main_page.clone(), config.page_path.clone());
        let title_bar = MainTitleBar {
            page_path,
            controls,
            update: ui.update.clone(),
            send: ui.data.backend_handle.clone(),
        };

        // Pages sit in a centred column on wide windows, with room on both sides.
        let column = |content: AnyElement| {
            h_flex()
                .w_full()
                .justify_center()
                .px(crate::aurora_ui::tokens::SPACE_3)
                .child(div().w_full().h_full().max_w(crate::aurora_ui::tokens::CONTENT_MAX).child(content))
        };
        if scrollable {
            v_flex()
                .size_full()
                .child(title_bar)
                .child(div().flex_1().overflow_hidden().child(
                    v_flex().size_full().overflow_y_scrollbar().child(column(page)),
                ))
        } else {
            v_flex()
                .size_full()
                .child(title_bar)
                .child(column(page).flex_1().min_h_0())
        }
    }
}

impl LauncherUI {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let instance_names = data.instances.read(cx).entries.iter().map(|(id, entry)| {
            (*id, entry.read(cx).name.clone())
        }).collect();
        let recent_instances = data
            .instances
            .read(cx)
            .entries
            .values()
            .filter_map(|entry| {
                let entry = entry.read(cx).clone();
                if entry.name == schema::quickplay::INSTANCE_NAME {
                    None
                } else {
                    Some(entry)
                }
            })
            .take(3)
            .collect();

        let _instance_added_subscription =
            cx.subscribe::<_, InstanceAddedEvent>(&data.instances, |this, _, event, cx| {
                if event.instance.name == schema::quickplay::INSTANCE_NAME {
                    return;
                }
                this.instance_names.insert(event.instance.id, event.instance.name.clone());
                if this.recent_instances.is_full() {
                    this.recent_instances.pop();
                }
                let _ = this.recent_instances.insert(0, event.instance.clone());
                cx.notify();
            });
        let _instance_modified_subscription =
            cx.subscribe_in::<_, InstanceModifiedEvent>(&data.instances, window, |this, _, event, window, cx| {
                let new_name = &event.instance.name;
                if let Some(name) = this.instance_names.get_mut(&event.instance.id) && name != new_name {
                    InterfaceConfig::move_instance_metadata(name, new_name, cx);
                    *name = new_name.clone();
                }
                if let Some(existing) = this.recent_instances.iter_mut().find(|instance| instance.id == event.instance.id) {
                    *existing = event.instance.clone();
                    cx.notify();
                }
                if let LauncherPage::InstancePage(page) = &this.page
                    && page.read(cx).instance.read(cx).id == event.instance.id
                {
                    let page_path = InterfaceConfig::get_mut(cx).page_path.clone();
                    this.switch_page(PageType::InstancePage { name: event.instance.name.clone() }, &*page_path, window, cx);
                }
                cx.notify();
            });
        let _instance_removed_subscription =
            cx.subscribe_in::<_, InstanceRemovedEvent>(&data.instances, window, |this, _, event, window, cx| {
                if let Some(name) = this.instance_names.remove(&event.id) {
                    InterfaceConfig::remove_instance_metadata(&name, cx);
                }
                this.recent_instances.retain(|entry| entry.id != event.id);

                if let LauncherPage::InstancePage(page) = &this.page
                    && page.read(cx).instance.read(cx).id == event.id
                {
                    this.switch_page(PageType::Instances, &[], window, cx);
                }
                cx.notify();
            });
        let _instance_moved_to_top_subscription =
            cx.subscribe::<_, InstanceMovedToTopEvent>(&data.instances, |this, _, event, cx| {
                if event.instance.name == schema::quickplay::INSTANCE_NAME {
                    return;
                }
                this.recent_instances.retain(|entry| entry.id != event.instance.id);
                if this.recent_instances.is_full() {
                    this.recent_instances.pop();
                }
                let _ = this.recent_instances.insert(0, event.instance.clone());
                cx.notify();
            });

        let config = InterfaceConfig::get(cx);

        let mut default_sidebar_width = config.sidebar_width;
        if default_sidebar_width <= 0.0 {
            default_sidebar_width = (MIN_SIDEBAR_WIDTH + MAX_SIDEBAR_WIDTH)/2.0;
        } else if default_sidebar_width < MIN_SIDEBAR_WIDTH {
            let min_distance = (default_sidebar_width - MIN_SIDEBAR_WIDTH).abs();
            let icon_distance = (default_sidebar_width - ICONIZED_SIDEBAR_WIDTH).abs();
            if icon_distance < min_distance {
                default_sidebar_width = ICONIZED_SIDEBAR_WIDTH;
            } else {
                default_sidebar_width = MIN_SIDEBAR_WIDTH;
            }
        }

        // The sidebar's widths are saved for the default font size and grow with a larger one, so names keep their
        // room. The iconized width stays fixed.
        let scale = config.font_size.unwrap_or(crate::interface_config::DEFAULT_FONT_SIZE).clamp(8, 32) as f32
            / crate::interface_config::DEFAULT_FONT_SIZE as f32;
        let scaled_width = if default_sidebar_width == ICONIZED_SIDEBAR_WIDTH { default_sidebar_width } else { default_sidebar_width * scale };
        let sidebar_state = ResizePanelState::new(px(scaled_width), px(MIN_SIDEBAR_WIDTH * scale), px(MAX_SIDEBAR_WIDTH * scale))
            .snap_point(px(ICONIZED_SIDEBAR_WIDTH))
            .on_resize(move |width, _, cx| {
                let width = width.as_f32();
                InterfaceConfig::get_mut(cx).sidebar_width = if width == ICONIZED_SIDEBAR_WIDTH { width } else { width / scale };
            });

        let main_page = config.main_page.clone();
        let original_page_path = config.page_path.clone();

        // If main_page failed to deserialize, also reset the path
        if main_page == PageType::Instances {
            let config = InterfaceConfig::get_mut(cx);
            config.page_path = [].into();
        }

        let mut pending_page = None;

        Self::offer_aurora2_import(&data.backend_handle, window, cx);
        // For capturing screenshots: open Settings on a page at startup.
        if let Some(page) = std::env::var("AURORA_OPEN_SETTINGS_PAGE").ok().and_then(|page| page.parse::<usize>().ok()) {
            let data = data.clone();
            cx.defer_in(window, move |_, window, cx| {
                crate::settings::open_settings_window_at(window, &data, Some(page), cx);
            });
        }
        cx.observe_window_appearance(window, |_, _, cx| {
            if InterfaceConfig::get(cx).theme_mode == crate::interface_config::AuroraThemeMode::Auto {
                InterfaceConfig::apply_theme(cx, false);
            }
        }).detach();

        let page = match Self::create_page(&data, main_page.clone(), window, cx) {
            Ok(page) => page,
            Err(page_type) => {
                pending_page = Some((main_page, original_page_path));

                let config = InterfaceConfig::get_mut(cx);
                config.main_page = page_type.clone();
                config.page_path = [].into();
                Self::create_page(&data, page_type, window, cx).unwrap()
            },
        };

        Self {
            data: data.clone(),
            page,
            update: None,
            sidebar_state,
            recent_instances,
            instance_names,
            page_history_backwards: VecDeque::with_capacity(32),
            page_history_forwards: Vec::new(),
            previous_pages: FxHashMap::default(),
            pending_page,
            _instance_added_subscription,
            _instance_modified_subscription,
            _instance_removed_subscription,
            _instance_moved_to_top_subscription,
        }
    }

    fn create_page(data: &DataEntities, page: PageType, window: &mut Window, cx: &mut Context<Self>) -> Result<LauncherPage, PageType> {
        match page {
            PageType::Home => {
                Ok(LauncherPage::Home(cx.new(|cx| HomePage::new(data, window, cx))))
            },
            PageType::Instances => {
                Ok(LauncherPage::Instances(cx.new(|cx| InstancesPage::new(data, window, cx))))
            },
            PageType::Skins => {
                Ok(LauncherPage::Skins(cx.new(|cx| SkinsPage::new(data, window, cx))))
            },
            PageType::Modrinth { installing_for } => {
                let installing_for = installing_for.as_ref().map(|name| InstanceEntries::find_id_by_name(&data.instances, name, cx));

                if let Some(None) = installing_for {
                    return Err(PageType::Modrinth { installing_for: None })
                }

                let page = cx.new(|cx| {
                    ModrinthSearchPage::new(installing_for.flatten(), data, window, cx)
                });
                Ok(LauncherPage::Modrinth(page))
            },
            PageType::Curseforge { installing_for } => {
                if !schema::curseforge::curseforge_enabled() {
                    return Err(PageType::Modrinth { installing_for: None });
                }

                let installing_for = installing_for.as_ref().map(|name| InstanceEntries::find_id_by_name(&data.instances, name, cx));

                if let Some(None) = installing_for {
                    return Err(PageType::Curseforge { installing_for: None })
                }

                let page = cx.new(|cx| {
                    CurseforgeSearchPage::new(installing_for.flatten(), data, window, cx)
                });
                Ok(LauncherPage::Curseforge(page))
            },
            PageType::Import => {
                Ok(LauncherPage::Import(cx.new(|cx| ImportPage::new(data, window, cx))))
            },
            PageType::Syncing => {
                Ok(LauncherPage::Syncing(cx.new(|cx| SyncingPage::new(data, window, cx))))
            },
            PageType::ModrinthProject { project_id, install_for, project_title } => {
                let install_for_id = install_for.as_ref().map(|name| InstanceEntries::find_id_by_name(&data.instances, name, cx));

                if let Some(None) = install_for_id {
                    return Err(PageType::ModrinthProject { project_id, install_for: None, project_title })
                }

                let project_id = project_id.clone();
                let page = cx.new(|cx| {
                    ModrinthProjectPage::new(project_id, install_for_id.flatten(), data, window, cx,)
                });
                Ok(LauncherPage::ModrinthProject(page))
            },
            PageType::InstancePage { ref name } => {
                let Some(id) = InstanceEntries::find_id_by_name(&data.instances, name, cx) else {
                    return Err(PageType::Instances);
                };

                Ok(LauncherPage::InstancePage(cx.new(|cx| {
                    InstancePage::new(id, data, window, cx)
                })))
            },
        }
    }

    /// Once, when Aurora Launcher 2.x data with instances is found, opens the Import page with it already detected.
    fn offer_aurora2_import(backend_handle: &bridge::handle::BackendHandle, window: &mut Window, cx: &mut Context<Self>) {
        if InterfaceConfig::get(cx).offered_aurora2_import {
            return;
        }
        let Some(base_dirs) = directories::BaseDirs::new() else {
            return;
        };
        let launcher = bridge::import::OtherLauncher::Aurora2;
        let path = launcher.default_path(&base_dirs);
        let (send, recv) = tokio::sync::oneshot::channel();
        backend_handle.send(bridge::message::MessageToBackend::GetImportFromOtherLauncherJob { channel: send, launcher, path: path.clone() });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(job)) = recv.await else {
                return;
            };
            if job.paths.is_empty() {
                return;
            }
            _ = this.update_in(cx, |this, window, cx| {
                InterfaceConfig::get_mut(cx).offered_aurora2_import = true;
                this.switch_page(PageType::Import, &[], window, cx);
                if let LauncherPage::Import(page) = &this.page {
                    page.update(cx, |page, cx| page.open_import_job(launcher, path, cx));
                }
                window.push_notification((NotificationType::Info, SharedString::from(t::aurora::import_2x_found())), cx);
            });
        })
        .detach();
    }

    pub fn switch_page(&mut self, page: PageType, page_path: &[PageType], window: &mut Window, cx: &mut Context<Self>) {
        let page_path: Arc<[PageType]> = page_path.into();

        let config = InterfaceConfig::get(cx);
        if config.main_page == page {
            return;
        }

        self.page_history_forwards.clear();
        if self.page_history_backwards.len() >= 32 {
            self.page_history_backwards.pop_back();
        }
        self.page_history_backwards.push_front((config.main_page.clone(), config.page_path.clone()));

        self.switch_page_without_history(page, page_path, window, cx);
    }

    fn switch_page_without_history(&mut self, page: PageType, page_path: Arc<[PageType]>, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_page = None;

        let config = InterfaceConfig::get_mut(cx);
        let previous_page_type = std::mem::replace(&mut config.main_page, page.clone());
        config.main_page = page.clone();
        config.page_path = page_path.clone();

        if let Some(previous_page) = self.previous_pages.remove(&page) {
            self.page = previous_page;
            self.previous_pages.retain(|k, _| page_path.contains(k));
            cx.notify();
            return;
        }

        match Self::create_page(&self.data, page, window, cx) {
            Ok(page) => {
                let previous_page = std::mem::replace(&mut self.page, page);
                if page_path.contains(&previous_page_type) {
                    self.previous_pages.insert(previous_page_type, previous_page);
                }
                self.previous_pages.retain(|k, _| page_path.contains(k));
            },
            Err(fallback) => {
                let config = InterfaceConfig::get_mut(cx);
                config.main_page = fallback.clone();
                config.page_path = [].into();
                self.previous_pages.clear();
                self.page = Self::create_page(&self.data, fallback, window, cx).unwrap();
            },
        }

        cx.notify();
    }

    pub fn nav_backwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((page, page_path)) = self.page_history_backwards.pop_front() else {
            return;
        };

        let config = InterfaceConfig::get(cx);
        self.page_history_forwards.push((config.main_page.clone(), config.page_path.clone()));

        self.switch_page_without_history(page, page_path, window, cx);
    }

    pub fn nav_forwards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((page, page_path)) = self.page_history_forwards.pop() else {
            return;
        };

        let config = InterfaceConfig::get(cx);
        self.page_history_backwards.push_front((config.main_page.clone(), config.page_path.clone()));

        self.switch_page_without_history(page, page_path, window, cx);
    }
}

impl Render for LauncherUI {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(pending_page) = self.pending_page.clone() {
            if let Ok(page) = Self::create_page(&self.data, pending_page.0.clone(), window, cx) {
                self.pending_page = None;
                self.previous_pages.clear();
                self.page_history_forwards.clear();
                self.page_history_backwards.clear();

                let config = InterfaceConfig::get_mut(cx);
                config.main_page = pending_page.0.clone();
                config.page_path = pending_page.1.clone();

                self.page = page;
            }
        }

        let (page_type, show_skins, iconized_sidebar, show_sidebar_icons) = {
            let config = InterfaceConfig::get(cx);
            (config.main_page.clone(), !config.hide_skins, config.sidebar_width == ICONIZED_SIDEBAR_WIDTH, config.show_sidebar_icons)
        };


        let page_groups: &[(&'static str, &[(bool, &'static str, PandoraIcon, PageType)])] = &[
            ("Minecraft", &[
                (true, t::aurora::home(), PandoraIcon::House, PageType::Home),
                (true, t::instance::title(), PandoraIcon::Box, PageType::Instances),
            ]),
            (t::instance::content::title(), &[
                (true, modrinth_label(), PandoraIcon::Compass, PageType::Modrinth { installing_for: None }),
                (schema::curseforge::curseforge_enabled(), t::curseforge::name(), PandoraIcon::Anvil, PageType::Curseforge { installing_for: None }),
                (show_skins, t::skins::title(), PandoraIcon::FaceSlightlySmiling, PageType::Skins),
            ]),
            (t::instance::sync::files(), &[
                (true, t::import::label(), PandoraIcon::Download, PageType::Import),
                (true, t::instance::sync::label(), PandoraIcon::RefreshCcw, PageType::Syncing),
            ]),
        ];

        let sidebar_pages = if !iconized_sidebar {
            use crate::aurora_ui::{components, tokens::*};
            let muted = cx.theme().muted_foreground;

            let mut pages = v_flex().gap(SPACE_1);
            for (_, group_entries) in page_groups {
                for (show, title, _, page) in *group_entries {
                    // Instances live in their own section below.
                    if !*show || *page == PageType::Instances {
                        continue;
                    }
                    let page = page.clone();
                    let selected = page_type == page;
                    pages = pages.child(components::selectable(selected, cx)
                        .id(*title)
                        .flex()
                        .items_center()
                        .gap(SPACE_3)
                        .px(SPACE_2)
                        .h(CONTROL_LG)
                        .font_weight(FontWeight::MEDIUM)
                        .when(show_sidebar_icons, |this| this.child(nav_icon(nav_symbol(&page), selected, cx)))
                        .child(*title)
                        .on_click(cx.listener(move |launcher, _, window, cx| {
                            launcher.switch_page(page.clone(), &[], window, cx);
                        })));
                }
            }

            let on_instances = page_type == PageType::Instances;
            let instances_header = h_flex()
                .px(SPACE_2)
                .pt(SPACE_4)
                .pb(SPACE_2)
                .gap(SPACE_2)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if on_instances { cx.theme().primary } else { muted })
                .child(div()
                    .id("instances-section")
                    .flex_1()
                    .cursor_pointer()
                    .child(t::instance::title().to_uppercase())
                    .on_click(cx.listener(|launcher, _, window, cx| {
                        launcher.switch_page(PageType::Instances, &[], window, cx);
                    })))
                .child(div()
                    .id("instances-create")
                    .cursor_pointer()
                    .child(PandoraIcon::Plus)
                    .tooltip(|window, cx| Tooltip::new(t::instance::create()).build(window, cx))
                    .on_click({
                        let data = self.data.clone();
                        move |_, window, cx| {
                            crate::modals::create_instance::open_create_instance(data.metadata.clone(),
                                data.instances.clone(), data.backend_handle.clone(), window, cx);
                        }
                    }));

            let instances: Vec<InstanceEntry> = self.data.instances.read(cx).entries.values()
                .map(|entry| entry.read(cx).clone())
                .filter(|entry| entry.name != schema::quickplay::INSTANCE_NAME)
                .collect();
            let mut instance_list = v_flex().gap(SPACE_1);
            for instance in instances {
                let name = instance.name.clone();
                let selected = page_type == PageType::InstancePage { name: name.clone() };
                let details = format!("{} · {}", instance.configuration.minecraft_version,
                    instance.configuration.loader.pretty_name());
                instance_list = instance_list.child(components::selectable(selected, cx)
                    .id(SharedString::from(format!("sidebar-instance-{name}")))
                    .flex()
                    .items_center()
                    .gap(SPACE_3)
                    .px(SPACE_2)
                    .py(SPACE_2)
                    .child(instance_icon(&instance, ICON_SIDEBAR, cx))
                    .child(v_flex()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(name.clone()))
                        .child(div().text_sm().text_color(muted).truncate().child(details)))
                    .on_click(cx.listener(move |launcher, _, window, cx| {
                        // The instance last opened is the one Home plays.
                        InterfaceConfig::get_mut(cx).home_instance = Some(name.clone());
                        launcher.switch_page(PageType::InstancePage { name: name.clone() }, &[PageType::Instances], window, cx);
                    })));
            }

            v_flex()
                .flex_1()
                .min_h_0()
                .px(SPACE_3)
                .child(pages)
                .child(instances_header)
                .child(instance_list)
                .overflow_y_scrollbar()
                .into_any_element()
        } else {
            let mut groups = Vec::new();

            for (_group_name, group_entries) in page_groups {
                let mut group = v_flex()
                    .items_center().min_w_full().max_w_full().w_full()
                    .min_h_0()
                    .gap_y_0p5();
                for (show, title, _, page) in *group_entries {
                    if !*show {
                        continue;
                    }
                    let title = *title;
                    let page = page.clone();
                    group = group.child(div()
                        .id(title)
                        .p_2()
                        .rounded(cx.theme().radius)
                        .when_else(page_type == page, |this| {
                            this.bg(cx.theme().sidebar_accent)
                                .text_color(cx.theme().sidebar_accent_foreground)
                        }, |this| {
                            this.hover(|this| {
                                this.bg(cx.theme().sidebar_accent)
                                    .text_color(cx.theme().sidebar_accent_foreground)
                            })
                        })
                        .child(nav_icon(nav_symbol(&page), page_type == page, cx))
                        .tooltip(move |window, cx| {
                            Tooltip::new(title).build(window, cx)
                        })
                        .on_click(cx.listener(move |launcher, _, window, cx| {
                            launcher.switch_page(page.clone(), &[], window, cx);
                        })));
                }
                groups.push(group.into_any_element());
            }

            if !self.recent_instances.is_empty() {
                let mut group = v_flex()
                    .items_center().min_w_full().max_w_full().w_full()
                    .min_h_0()
                    .gap_y_0p5();

                for instance in &self.recent_instances {
                    let name = instance.name.clone();
                    let active = page_type == PageType::InstancePage { name: name.clone() };

                    let icon = instance_icon(instance, crate::aurora_ui::tokens::ICON_ROW, cx);

                    group = group.child(div()
                        .id(name.clone())
                        .p_2()
                        .rounded(cx.theme().radius)
                        .when_else(active, |this| {
                            this.bg(cx.theme().sidebar_accent)
                                .text_color(cx.theme().sidebar_accent_foreground)
                        }, |this| {
                            this.hover(|this| {
                                this.bg(cx.theme().sidebar_accent)
                                    .text_color(cx.theme().sidebar_accent_foreground)
                            })
                        })
                        .child(icon)
                        .tooltip({
                            let name = name.clone();
                            move |window, cx| {
                                Tooltip::new(name.clone()).build(window, cx)
                            }
                        })
                        .on_click(cx.listener(move |launcher, _, window, cx| {
                            launcher.switch_page(PageType::InstancePage { name: name.clone() }, &[PageType::Instances], window, cx);
                        })));
                }
                groups.push(group.into_any_element());
            }

            v_flex()
                .items_center().min_w_full().max_w_full().w_full()
                .min_h_0()
                .pt_1()
                .px_2()
                .gap_y_3()
                .children(groups)
                .overflow_y_scrollbar()
                .into_any_element()
        };


        let accounts = self.data.accounts.read(cx);
        let (account_head, account_name) = if let Some(account) = &accounts.selected_account {
            let account_name = account.username(InterfaceConfig::get(cx).hide_usernames);
            let hide_skins = InterfaceConfig::get(cx).hide_skins;

            let head = if hide_skins {
                gpui::img(ImageSource::Resource(Resource::Embedded("images/hidden_head.png".into())))
            } else if let Some(head) = &account.head {
                let resize = png_render_cache::ImageTransformation::Resize { width: 32, height: 32 };
                png_render_cache::render_with_transform(head.clone(), resize, cx)
            } else {
                gpui::img(ImageSource::Resource(Resource::Embedded("images/default_head.png".into())))
            };
            (head, account_name)
        } else {
            (
                gpui::img(ImageSource::Resource(Resource::Embedded("images/default_head.png".into()))),
                t::account::none().into(),
            )
        };

        let account_button = h_flex()
            .id("account-button")
            .flex_1()
            .min_w_0()
            .px(crate::aurora_ui::tokens::SPACE_1)
            .py(crate::aurora_ui::tokens::SPACE_2)
            .gap(crate::aurora_ui::tokens::SPACE_2)
            .when(iconized_sidebar, |this| this.justify_center())
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(rems(1.0))
            .rounded(cx.theme().radius)
            .hover(|this| {
                this.bg(cx.theme().sidebar_accent)
                    .text_color(cx.theme().sidebar_accent_foreground)
            })
            .child(crate::aurora_ui::components::icon_frame(account_head.size_full(), crate::aurora_ui::tokens::ICON_SIDEBAR, cx))
            .when(!iconized_sidebar, |this| {
                this.child(div().min_w_0().flex_1().truncate().child(account_name)).child(
                    div()
                        .flex_none()
                        .text_color(cx.theme().muted_foreground)
                        .child(PandoraIcon::ChevronsUpDown),
                )
            })
            .on_click({
                let data = self.data.clone();
                move |_, window, cx| {
                    let build = crate::modals::accounts::build_accounts_sheet(&data, window, cx);
                    window.open_sheet_at(gpui_component::Placement::Left, cx, build);
                }
            });

        let settings_button = div()
            .id("settings-button")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(crate::aurora_ui::tokens::CONTROL_MD)
            .rounded(cx.theme().radius)
            .hover(|this| {
                this.bg(cx.theme().sidebar_accent)
                    .text_color(cx.theme().sidebar_accent_foreground)
            })
            .child(footer_symbol("settings", cx))
            .tooltip(move |window, cx| Tooltip::new(t::settings::title()).build(window, cx))
            .on_click({
                let data = self.data.clone();
                move |_, window, cx| {
                    crate::settings::open_settings_window(window, &data, cx);
                }
            });
        let bug_report_button = div()
            .id("bug-report-button")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(crate::aurora_ui::tokens::CONTROL_MD)
            .rounded(cx.theme().radius)
            .hover(|this| {
                this.bg(cx.theme().sidebar_accent)
                    .text_color(cx.theme().sidebar_accent_foreground)
            })
            .child(footer_symbol("feedback", cx))
            .tooltip(move |window, cx| {
                Tooltip::new(t::system::report_bug()).build(window, cx)
            })
            .on_click({
                move |_, window, cx| {
                    open_bug_report_url(window, cx);
                }
            });
        let discord_invite = option_env!("DISCORD_INVITE").unwrap_or("");
        let discord_button = div()
            .id("discord-button")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(crate::aurora_ui::tokens::CONTROL_MD)
            .rounded(cx.theme().radius)
            .hover(|this| {
                this.bg(cx.theme().sidebar_accent)
                    .text_color(cx.theme().sidebar_accent_foreground)
            })
            .child(PandoraIcon::Discord)
            .tooltip(move |window, cx| {
                Tooltip::new(t::system::join_discord()).build(window, cx)
            })
            .on_click({
                move |_, _, cx| {
                    cx.open_url(discord_invite);
                }
            });

        let header_drag_state = window.use_keyed_state("sidebar-header-drag-state", cx, |_, _| TitleBarState::default());
        let header = h_flex()
            .id("sidebar-header")
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down_out(window.listener_for(&header_drag_state, |state, _, _, _| {
                state.should_move = false;
            }))
            .when(cfg!(target_os = "linux"), |this| {
                this.on_double_click(|_, window, _| window.zoom_window())
            })
            .when(cfg!(target_os = "macos"), |this| {
                this.on_double_click(|_, window, _| window.titlebar_double_click())
            })
            .on_mouse_down(
                MouseButton::Left,
                window.listener_for(&header_drag_state, |state, _, _, _| {
                    state.should_move = true;
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                window.listener_for(&header_drag_state, |state, _, _, _| {
                    state.should_move = false;
                }),
            )
            .on_mouse_move(window.listener_for(&header_drag_state, |state, _, window, _| {
                if state.should_move {
                    state.should_move = false;
                    window.start_window_move();
                }
            }))
            .when_else(cfg!(target_os = "macos"), |this| this.pt(px(40.0)), |this| this.pt(crate::aurora_ui::tokens::SPACE_4))
            .px(crate::aurora_ui::tokens::SPACE_4)
            .pb(crate::aurora_ui::tokens::SPACE_4)
            .gap(crate::aurora_ui::tokens::SPACE_3)
            .flex_1()
            .min_w_0()
            .when_else(iconized_sidebar, |this| this.justify_center(), |this| this.justify_start())
            .text_lg()
            .font_weight(FontWeight::BOLD)
            .child(aurora_mark(cx))
            .when(!iconized_sidebar, |this| this.child(t::common::app_name()));
        let footer_buttons = h_flex()
            .when(iconized_sidebar, |this| this.flex_col())
            .child(settings_button)
            .child(bug_report_button)
            .when(!discord_invite.is_empty(), |this| this.child(discord_button));
        // Settings and bug report sit beside the brand (outside its window-drag area), leaving the footer to the
        // account; an iconized sidebar keeps them stacked in the footer.
        let (header, footer) = if iconized_sidebar {
            let footer =
                v_flex().pb_2().px_2().items_center().min_w_full().max_w_full().w_full().child(footer_buttons).child(account_button);
            (header.into_any_element(), footer)
        } else {
            let header = h_flex()
                .w_full()
                .items_center()
                .pr(crate::aurora_ui::tokens::SPACE_3)
                .child(header)
                .child(footer_buttons.flex_none())
                .into_any_element();
            let footer = v_flex()
                .px(crate::aurora_ui::tokens::SPACE_3)
                .pb(crate::aurora_ui::tokens::SPACE_3)
                .gap(crate::aurora_ui::tokens::SPACE_2)
                .child(crate::aurora_ui::components::groove())
                .child(account_button);
            (header, footer)
        };
        let sidebar = v_flex()
            .size_full()
            .min_size_full()
            .max_size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(header)
            .child(sidebar_pages)
            .child(footer);

        ResizePanel::new(&self.sidebar_state, sidebar, self.page.clone().render(&self, window, cx))
    }
}

fn open_bug_report_url(window: &mut Window, cx: &mut App) {
    let mut body = String::from(r#"## Description of bug
(Write here)

## Steps to reproduce
(Write here)

## This issue is unique
- [ ] I've searched the other issues and didn't see an issue describing the same bug

## Environment
"#);

    use std::fmt::Write;
    _ = writeln!(&mut body, "Version: {:?}", option_env!("PANDORA_RELEASE_VERSION"));
    _ = writeln!(&mut body, "Distributor: {:?}", option_env!("PANDORA_DISTRIBUTION"));
    _ = writeln!(&mut body, "OS: {} ({})", std::env::consts::OS, std::env::consts::ARCH);

    if cfg!(target_os = "linux") {
        if let Ok(os_release) = std::fs::read_to_string("/etc/os-release") {
            for line in os_release.lines() {
                let line = line.trim_ascii();
                if let Some(name) = line.strip_prefix("NAME=") {
                    _ = writeln!(&mut body, "OS Name: {}", name);
                } else if let Some(version) = line.strip_prefix("VERSION=") {
                    _ = writeln!(&mut body, "OS Version: {}", version);
                }
            }
        }

        _ = writeln!(&mut body, "Desktop: {:?}", std::env::var_os("XDG_CURRENT_DESKTOP"));

        if let Some(snap_name) = std::env::var_os("SNAP_NAME") {
            _ = writeln!(&mut body, "Snap: {:?}", snap_name);
        }
        if let Some(snap_name) = std::env::var_os("FLATPAK_ID") {
            _ = writeln!(&mut body, "Flatpak ID: {:?}", snap_name);
        }
        if std::env::var_os("APPIMAGE").is_some() {
            body.push_str("AppImage: true\n");
        }
    }

    let Some(github) = option_env!("GITHUB_REPOSITORY_URL") else {
        let mut notification: Notification = (NotificationType::Error, SharedString::from("Unable to report bug, GITHUB_REPOSITORY_URL was not set at compile time")).into();
        notification = notification.autohide(false);
        window.push_notification(notification, cx);
        return;
    };

    cx.open_url(&format!("{}/issues/new?body={}", github, urlencoding::encode(&body)));
}

/// The Material Symbol shown for a page in the sidebar.
fn nav_symbol(page: &PageType) -> &'static str {
    match page {
        PageType::Home => "home",
        PageType::Instances | PageType::InstancePage { .. } => "apps",
        PageType::Modrinth { .. } | PageType::ModrinthProject { .. } => "explore",
        PageType::Curseforge { .. } => "construction",
        PageType::Skins => "checkroom",
        PageType::Import => "download",
        PageType::Syncing => "sync",
    }
}

/// A page's icon tile in the sidebar: the theme color with the symbol in its text color when the page is open, a
/// quiet raised tile otherwise.
fn nav_icon(symbol: &'static str, selected: bool, cx: &App) -> AnyElement {
    use crate::aurora_ui::{bevel, components, tokens::*};

    let theme = cx.theme();
    let (face, color) = if selected {
        (components::accent_face(cx), theme.primary_foreground)
    } else {
        (div().bg(theme.secondary), theme.sidebar_foreground.opacity(0.85))
    };
    face.relative()
        .flex_none()
        .size(NAV_ICON)
        .p(SPACE_1)
        .child(symbols::icon(Some(symbol), color))
        .child(bevel::overlay(bevel::Bevel::Raised, BEVEL_SM))
        .into_any_element()
}

/// A Material Symbol for a footer button.
/// A utility button's symbol beside the logo: small and muted, so the logo and the pages lead.
fn footer_symbol(symbol: &'static str, cx: &App) -> AnyElement {
    div()
        .size(crate::aurora_ui::tokens::ICON_INLINE)
        .child(symbols::icon(Some(symbol), cx.theme().muted_foreground))
        .into_any_element()
}

/// Aurora's teal-and-violet ribbon on a bevelled square tile.
fn aurora_mark(cx: &App) -> AnyElement {
    use crate::aurora_ui::{components, tokens::{ICON_SIDEBAR, SPACE_1}};
    let tile = components::raised_face(cx)
        .flex()
        .items_center()
        .justify_center()
        .size(ICON_SIDEBAR)
        .p(SPACE_1)
        .child(
            gpui::img(ImageSource::Resource(Resource::Embedded("images/aurora-mark.png".into())))
                .size_full()
                .object_fit(ObjectFit::Contain),
        );
    components::raised(tile)
}

/// An instance's icon (its own image or its fallback icon) at `size`, with a raised bevel.
pub fn instance_icon(instance: &InstanceEntry, size: Rems, cx: &mut App) -> AnyElement {
    use crate::aurora_ui::components;

    let size_px = size.0 * cx.theme().font_size.as_f32();
    let icon = if let Some(icon) = instance.icon.clone() {
        let pixels = size_px.round() as u32;
        let transform = png_render_cache::ImageTransformation::Resize { width: pixels, height: pixels };
        png_render_cache::render_with_transform(icon, transform, cx).size_full().into_any_element()
    } else if let Some(icon_path) = instance.configuration.instance_fallback_icon {
        embedded_icon_art(icon_path.as_str(), px(size_px), cx)
    } else {
        // No icon of its own: a block picked from the instance's name.
        let block = crate::aurora_ui::block_art::Block::for_name(&instance.name);
        crate::aurora_ui::block_art::block_art(block, cx).into_any_element()
    };
    components::icon_frame(icon, size, cx)
}

/// How an instance icon that is a Material Symbol is stored in `instance_fallback_icon`: `symbol:<name>`. Anything
/// else there is one of the bundled SVG icons.
pub const SYMBOL_ICON_PREFIX: &str = "symbol:";

/// The art of a chosen icon inside a frame `frame` wide: a Material Symbol in the theme color, or a bundled SVG.
pub fn embedded_icon_art(path: &str, frame: Pixels, cx: &App) -> AnyElement {
    match path.strip_prefix(SYMBOL_ICON_PREFIX) {
        Some(name) => div()
            .size_full()
            .p(frame * 0.08)
            .child(symbols::icon(Some(name), crate::aurora_ui::theme::lifted(cx.theme().primary)))
            .into_any_element(),
        None => Icon::default().path(SharedString::from(path.to_owned())).size(frame * 0.55).into_any_element(),
    }
}

/// A chosen icon (an image or an embedded icon) in its frame, as a preview `size` wide.
pub fn icon_choice_preview(icon: &bridge::message::EmbeddedOrRaw, size: Rems, cx: &mut App) -> AnyElement {
    use crate::aurora_ui::components;

    let size_px = size.0 * cx.theme().font_size.as_f32();
    let art = match icon {
        bridge::message::EmbeddedOrRaw::Embedded(path) => embedded_icon_art(path, px(size_px), cx),
        bridge::message::EmbeddedOrRaw::Raw(data) => {
            let pixels = size_px.round() as u32;
            let transform = png_render_cache::ImageTransformation::Resize { width: pixels, height: pixels };
            png_render_cache::render_with_transform(data.clone(), transform, cx).size_full().into_any_element()
        },
    };
    components::icon_frame(art, size, cx)
}

/// The Modrinth browser is "Discover" while it is the only content source, and "Modrinth" beside CurseForge.
fn modrinth_label() -> &'static str {
    if schema::curseforge::curseforge_enabled() { t::modrinth::name() } else { t::aurora::discover() }
}
