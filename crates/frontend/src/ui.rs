use std::{collections::VecDeque, sync::Arc};

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, InteractiveElementExt, WindowExt, h_flex, scroll::ScrollableElement, tooltip::Tooltip, v_flex
};
use rustc_hash::FxHashMap;
use schema::pandora_update::UpdatePrompt;
use serde::{Deserialize, Serialize};

use crate::{
    component::{generic_title_bar::TitleBarState, main_title_bar::MainTitleBar, page_path::PagePath, resize_panel::{ResizePanel, ResizePanelState}}, entity::{
        DataEntities, account::AccountExt, instance::{InstanceAddedEvent, InstanceEntries, InstanceEntry, InstanceModifiedEvent, InstanceMovedToTopEvent, InstanceRemovedEvent}
    }, icon::PandoraIcon, interface_config::InterfaceConfig, pages::{curseforge_page::CurseforgeSearchPage, import::ImportPage, instance::instance_page::InstancePage, instances_page::InstancesPage, modrinth_page::ModrinthSearchPage, modrinth_project_page::ModrinthProjectPage, page::Page, home::HomePage, skins_page::SkinsPage, syncing_page::SyncingPage, update_center::UpdateCenterPage, whats_new::WhatsNewPage}, png_render_cache,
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
    UpdateCenter,
    WhatsNew,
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
            PageType::UpdateCenter => t::aurora::update_center_title().into(),
            PageType::WhatsNew => t::aurora::whats_new().into(),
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
    UpdateCenter(Entity<UpdateCenterPage>),
    WhatsNew(Entity<WhatsNewPage>),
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
            LauncherPage::UpdateCenter(entity) => process(entity, window, cx),
            LauncherPage::WhatsNew(entity) => process(entity, window, cx),
            LauncherPage::ModrinthProject(entity) => process(entity, window, cx),
            LauncherPage::InstancePage(entity) => process(entity, window, cx),
        };

        let config = InterfaceConfig::get(cx);
        let main_page = config.main_page.clone();
        let breadcrumb = config.page_path.clone();
        let manual_updates = config.manual_updates;
        let opacity = crate::aurora_ui::motion::reveal(&main_page, window, cx);
        let page_path = PagePath::new(ui.data.clone(), main_page, breadcrumb);
        let title_bar = MainTitleBar {
            page_path,
            controls,
            update: ui.update.clone().filter(|_| manual_updates),
            send: ui.data.backend_handle.clone(),
        };

        // Pages sit in a centred column on wide windows, with room on both sides.
        let column = |content: AnyElement| {
            h_flex()
                .w_full()
                .justify_center()
                .opacity(opacity)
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

/// Keep the sidebar independent of library ordering and skip never-played entries.
fn recent_instances(data: &DataEntities, cx: &App) -> heapless::Vec<InstanceEntry, 3> {
    let mut recent = heapless::Vec::<&InstanceEntry, 3>::new();
    for entity in data.instances.read(cx).entries.values() {
        let entry = entity.read(cx);
        if entry.name == schema::quickplay::INSTANCE_NAME || entry.playtime.last_played_unix_ms.is_none() {
            continue;
        }
        let index = recent.partition_point(|other| other.playtime.last_played_unix_ms >= entry.playtime.last_played_unix_ms);
        if index < recent.capacity() {
            if recent.is_full() {
                recent.pop();
            }
            let _ = recent.insert(index, entry);
        }
    }
    recent.into_iter().cloned().collect()
}

impl LauncherUI {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let instance_names = data.instances.read(cx).entries.iter().map(|(id, entry)| {
            (*id, entry.read(cx).name.clone())
        }).collect();
        let initial_recent = recent_instances(data, cx);

        let _instance_added_subscription =
            cx.subscribe::<_, InstanceAddedEvent>(&data.instances, |this, _, event, cx| {
                if event.instance.name == schema::quickplay::INSTANCE_NAME {
                    return;
                }
                this.instance_names.insert(event.instance.id, event.instance.name.clone());
                if event.instance.playtime.last_played_unix_ms.is_some() {
                    this.recent_instances = recent_instances(&this.data, cx);
                }
                cx.notify();
            });
        let _instance_modified_subscription =
            cx.subscribe_in::<_, InstanceModifiedEvent>(&data.instances, window, |this, _, event, window, cx| {
                let new_name = &event.instance.name;
                if let Some(name) = this.instance_names.get_mut(&event.instance.id) && name != new_name {
                    InterfaceConfig::move_instance_metadata(name, new_name, cx);
                    *name = new_name.clone();
                }
                if event.instance.playtime.last_played_unix_ms.is_some() {
                    this.recent_instances = recent_instances(&this.data, cx);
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
                if this.recent_instances.iter().any(|entry| entry.id == event.id) {
                    this.recent_instances = recent_instances(&this.data, cx);
                }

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
                this.recent_instances = recent_instances(&this.data, cx);
                cx.notify();
            });

        let config = InterfaceConfig::get(cx);

        let mut default_sidebar_width = config.sidebar_width;
        if default_sidebar_width <= 0.0 {
            default_sidebar_width = MIN_SIDEBAR_WIDTH;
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

        // For capturing screenshots: open Settings on a page at startup.
        if let Some(page) = std::env::var("AURORA_OPEN_SETTINGS_PAGE").ok().and_then(|page| page.parse::<usize>().ok()) {
            let data = data.clone();
            cx.defer_in(window, move |_, window, cx| {
                crate::settings::open_settings_window_at(window, &data, Some(page), cx);
            });
        }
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
            recent_instances: initial_recent,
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
            PageType::WhatsNew => Ok(LauncherPage::WhatsNew(cx.new(|cx| WhatsNewPage::new(data, cx)))),
            PageType::UpdateCenter if !InterfaceConfig::get(cx).manual_updates => Err(PageType::Home),
            PageType::UpdateCenter => {
                Ok(LauncherPage::UpdateCenter(cx.new(|cx| UpdateCenterPage::new(data, window, cx))))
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
        if !InterfaceConfig::get(cx).manual_updates {
            if matches!(self.pending_page, Some((PageType::UpdateCenter, _))) {
                self.pending_page = None;
            }
            if matches!(self.page, LauncherPage::UpdateCenter(_)) {
                self.switch_page_without_history(PageType::Home, [].into(), window, cx);
            }
        }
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

        let compact = window.viewport_size().width < window.rem_size() * crate::aurora_ui::tokens::COMPACT_WINDOW.0;
        let (page_type, show_skins, iconized_sidebar, show_sidebar_icons) = {
            let config = InterfaceConfig::get(cx);
            (
                config.main_page.clone(),
                !config.hide_skins,
                compact || config.sidebar_width == ICONIZED_SIDEBAR_WIDTH,
                config.show_sidebar_icons,
            )
        };


        let page_groups: &[(&'static str, &[(bool, &'static str, PandoraIcon, PageType)])] = &[
            ("Minecraft", &[
                (true, t::aurora::home(), PandoraIcon::House, PageType::Home),
                (true, t::instance::title(), PandoraIcon::Box, PageType::Instances),
                (InterfaceConfig::get(cx).manual_updates, t::aurora::update_center_title(), PandoraIcon::RefreshCcw, PageType::UpdateCenter),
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
                    if !*show {
                        continue;
                    }
                    let page = page.clone();
                    let selected = page_type == page;
                    pages = pages.child(components::selectable(selected, cx)
                        .id(*title)
                        .flex()
                        .items_center()
                        .gap(SPACE_2)
                        .px(SPACE_3)
                        .h(CONTROL_MD + SPACE_2)
                        .text_sm()
                        .when(selected, |row| row.font_weight(FontWeight::SEMIBOLD))
                        .when(show_sidebar_icons, |this| this.child(nav_icon(nav_symbol(&page), selected, cx)))
                        .child(*title)
                        .on_click(cx.listener(move |launcher, _, window, cx| {
                            launcher.switch_page(page.clone(), &[], window, cx);
                        })));
                }
            }

            let instances_header = h_flex()
                .px(SPACE_2)
                .pt(SPACE_4)
                .pb(SPACE_2)
                .gap(SPACE_2)
                .text_sm()
                .child(div().flex_1().text_color(muted).font_weight(FontWeight::SEMIBOLD).child(t::instance::recent()))
                .child(div()
                    .id("instances-section")
                    .cursor_pointer()
                    .text_color(cx.theme().link)
                    .hover(|style| style.underline())
                    .child(t::aurora::show_all_instances())
                    .on_click(cx.listener(|launcher, _, window, cx| {
                        launcher.switch_page(PageType::Instances, &[], window, cx);
                    })));

            // Keep complete shortcuts above the fixed footer on shorter windows.
            let height = window.viewport_size().height / window.rem_size();
            let shortcut_count = if height < 42.0 { 1 } else if height < 46.0 { 2 } else { 3 };
            let mut instance_list = v_flex().gap(SPACE_1);
            for instance in self.recent_instances.iter().take(shortcut_count) {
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
                    .py(SPACE_1)
                    .child(instance_icon(instance, ICON_SIDEBAR, cx))
                    .child(v_flex()
                        .min_w_0()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(name.clone()))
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
                .when(!self.recent_instances.is_empty(), |nav| nav.child(instances_header).child(instance_list))
                .pb(SPACE_3)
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
                    group = group.child(crate::aurora_ui::components::selectable(page_type == page, cx)
                        .id(title)
                        .p_2()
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

                    group = group.child(crate::aurora_ui::components::selectable(active, cx)
                        .id(name.clone())
                        .p_2()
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
        let signed_in = accounts.selected_account.is_some();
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
            (head.size_full().into_any_element(), account_name)
        } else {
            (
                Icon::new(PandoraIcon::CircleUser).size(crate::aurora_ui::tokens::ICON_INLINE).text_color(cx.theme().link).into_any_element(),
                t::aurora::readiness_sign_in().into(),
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
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .line_height(rems(1.0))
            .rounded(cx.theme().radius)
            .hover(|this| {
                this.bg(cx.theme().sidebar_accent)
                    .text_color(cx.theme().sidebar_accent_foreground)
            })
            .child(crate::aurora_ui::components::icon_frame(account_head, crate::aurora_ui::tokens::ICON_SIDEBAR, cx))
            .when(!iconized_sidebar, |this| {
                this.child(div().min_w_0().flex_1().truncate().child(account_name)).child(
                    div()
                        .flex_none()
                        .text_color(cx.theme().muted_foreground)
                        .child(if signed_in { PandoraIcon::ChevronsUpDown } else { PandoraIcon::ChevronRight }),
                )
            })
            .on_click({
                let data = self.data.clone();
                move |_, window, cx| {
                    let build = crate::modals::accounts::build_accounts_sheet(&data, window, cx);
                    window.open_sheet_at(gpui_component::Placement::Left, cx, build);
                }
            });

        let news_button = crate::aurora_ui::components::selectable(page_type == PageType::WhatsNew, cx)
            .id("whats-new-button")
            .role(Role::Button)
            .aria_label(t::aurora::whats_new())
            .focusable()
            .tab_stop(true)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(crate::aurora_ui::tokens::CONTROL_MD)
            .child(footer_symbol("newspaper", cx))
            .when(iconized_sidebar, |button| button.tooltip(|window, cx| Tooltip::new(t::aurora::whats_new()).build(window, cx)))
            .on_click(cx.listener(|launcher, _, window, cx| {
                launcher.switch_page(PageType::WhatsNew, &[], window, cx);
            }));
        let settings_button = div()
            .id("settings-button")
            .role(Role::Button)
            .aria_label(t::settings::title())
            .focusable()
            .tab_stop(true)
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
            .when(iconized_sidebar, |button| button.tooltip(|window, cx| Tooltip::new(t::settings::title()).build(window, cx)))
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
            .child(div().text_color(cx.theme().muted_foreground).child(PandoraIcon::Bug))
            .when(iconized_sidebar, |button| button.tooltip(|window, cx| Tooltip::new(t::system::report_bug()).build(window, cx)))
            .on_click({
                let launcher_dir = self.data.launcher_dir.clone();
                move |_, window, cx| {
                    crate::modals::bug_report::open_bug_report(launcher_dir.clone(), window, cx);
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
            .text_color(cx.theme().foreground)
            .font_weight(FontWeight::SEMIBOLD)
            .child(aurora_mark().size(crate::aurora_ui::tokens::ICON_SIDEBAR))
            .when(!iconized_sidebar, |this| this.child(t::common::app_name()));
        let footer_buttons = h_flex()
            .gap(crate::aurora_ui::tokens::SPACE_1)
            .when(iconized_sidebar, |this| this.flex_col())
            .when(!discord_invite.is_empty(), |this| this.child(discord_button));
        // Compact sidebars keep the utility controls stacked above the account.
        let (header, footer) = if iconized_sidebar {
            let footer =
                v_flex().pb_2().px_2().items_center().min_w_full().max_w_full().w_full().child(footer_buttons).child(news_button).child(settings_button).child(bug_report_button).child(account_button);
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
                .child(news_button
                    .w_full()
                    .justify_start()
                    .px(crate::aurora_ui::tokens::SPACE_2)
                    .gap(crate::aurora_ui::tokens::SPACE_2)
                    .text_sm()
                    .child(t::aurora::whats_new()))
                .child(settings_button
                    .w_full()
                    .justify_start()
                    .px(crate::aurora_ui::tokens::SPACE_2)
                    .gap(crate::aurora_ui::tokens::SPACE_2)
                    .text_sm()
                    .child(t::settings::title()))
                .child(bug_report_button
                    .w_full()
                    .justify_start()
                    .px(crate::aurora_ui::tokens::SPACE_2)
                    .gap(crate::aurora_ui::tokens::SPACE_2)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t::system::report_bug()))
                .child(crate::aurora_ui::components::groove())
                .child(account_button);
            (header, footer)
        };
        let sidebar = v_flex()
            .size_full()
            .min_size_full()
            .max_size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().muted_foreground)
            .child(header)
            .child(sidebar_pages)
            .child(footer);

        let page = self.page.clone().render(self, window, cx);
        // Keep the user's preferred width and drag state intact when the window is temporarily narrow.
        if compact {
            h_flex()
                .size_full()
                .child(div().flex_none().w(px(ICONIZED_SIDEBAR_WIDTH)).h_full().child(sidebar))
                .child(div().flex_1().min_w_0().h_full().child(page))
                .into_any_element()
        } else {
            ResizePanel::new(&self.sidebar_state, sidebar, page).into_any_element()
        }
    }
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
        PageType::Syncing => "autorenew",
        PageType::UpdateCenter => "system_update",
        PageType::WhatsNew => "newspaper",
    }
}

/// Unframed symbols share the active row's accent.
fn nav_icon(symbol: &'static str, selected: bool, cx: &App) -> AnyElement {
    let color = if selected { cx.theme().link } else { cx.theme().muted_foreground };
    div().flex_none()
        .size(crate::aurora_ui::tokens::ICON_INLINE)
        .child(symbols::icon(Some(symbol), color))
        .into_any_element()
}

/// A utility button's symbol beside the logo: small and muted, so the logo and the pages lead.
fn footer_symbol(symbol: &'static str, cx: &App) -> AnyElement {
    div()
        .size(crate::aurora_ui::tokens::ICON_INLINE)
        .child(symbols::icon(Some(symbol), cx.theme().muted_foreground))
        .into_any_element()
}

pub(crate) const AURORA_MARK_PATH: &str = "images/aurora.svg";

/// GPUI supersamples the vector mark and caches its mask at each display size.
pub(crate) fn aurora_mark() -> gpui::Svg {
    gpui::svg().path(AURORA_MARK_PATH).text_color(gpui::white()).flex_none()
}

/// An instance's icon (its own image or its fallback icon) at the requested size.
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
            .child(symbols::icon(Some(name), cx.theme().link))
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
