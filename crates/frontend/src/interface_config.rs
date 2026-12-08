use std::{cmp::Ordering, collections::BTreeSet, io::Write, path::Path, sync::Arc, time::Duration};

use bridge::instance::InstanceContentSummary;
use gpui::{App, AppContext, BorrowAppContext, SharedString, Task};
use rand::RngCore;
use rustc_hash::{FxHashMap, FxHashSet};
use schema::{
    curseforge::CurseforgeClassId,
    loader::Loader,
    modrinth::{ModrinthProjectType, ModrinthSearchIndex},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::{
    component::{instance_list::InstanceTagFilter, named_dropdown::DropdownName},
    game_output::LogSeverityFilter,
    pages::instance::instance_page::InstanceSubpageType,
    ui::PageType,
};

struct InterfaceConfigHolder {
    config: InterfaceConfig,
    write_task: Option<Task<()>>,
    save_queue: mpsc::UnboundedSender<(Vec<u8>, oneshot::Sender<()>)>,
    _save_worker: Task<()>,
}

impl gpui::Global for InterfaceConfigHolder {}

#[derive(Debug, Serialize, Deserialize)]
pub struct InterfaceConfig {
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub language: t::Language,

    // Theme
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub active_theme: Option<SharedString>,
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub font_family: Option<SharedString>,
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub font_size: Option<i32>,
    /// The theme color as `#RRGGBB`; unset means Aurora's default Indigo.
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub theme_color: Option<SharedString>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub theme_mode: AuroraThemeMode,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub show_advanced_customization: bool,

    // Window state
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub main_window_bounds: WindowBounds,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub main_page: PageType,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub page_path: Arc<[PageType]>,

    // Sidebar options
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub sidebar_width: f32,
    #[serde(default = "schema::default_true", deserialize_with = "schema::try_deserialize")]
    pub show_sidebar_icons: bool,
    /// The instance Home shows, by name; see `pages::home::home_instance`.
    #[serde(default, skip_serializing_if = "schema::skip_if_none", deserialize_with = "schema::try_deserialize")]
    pub home_instance: Option<SharedString>,

    // Instance management
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub quick_delete_mods: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub quick_delete_instance: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub preferred_add_content_source: PreferredAddContentSource,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_mods_sort_key: InstanceContentSortKey,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_mods_sort_enabled_first: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_resourcepacks_sort_key: InstanceContentSortKey,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_resourcepacks_sort_enabled_first: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_shaders_sort_key: InstanceContentSortKey,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_shaders_sort_enabled_first: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub show_snapshots_in_create_instance: bool,
    /// Whether Aurora Launcher 2.x data has already been offered for import on startup.
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub offered_aurora2_import: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instances_view_mode: InstancesViewMode,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_group_order: Vec<Arc<str>>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_groups_closed: FxHashSet<SharedString>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_subpage: InstanceSubpageType,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub playtime_range: PlaytimeRange,
    /// Lowercased trimmed server addresses pinned as favourites across Home, Overview, and Worlds.
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub favourite_servers: Arc<FxHashSet<String>>,
    /// Instance names pinned to the top of the Instances page.
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub pinned_instances: FxHashSet<String>,
    /// User-defined tags per instance name.
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_tags: FxHashMap<String, Vec<String>>,
    /// Content keys of favourited skins in the skin library.
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub favourite_skins: FxHashSet<String>,
    /// Optional user-assigned display names for skins, keyed by skin content.
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub skin_names: FxHashMap<String, String>,

    // Content
    #[serde(default = "schema::default_true", deserialize_with = "schema::try_deserialize")]
    pub content_install_latest: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub content_filter_version: bool,
    #[serde(default = "default_modrinth_project_type", deserialize_with = "schema::try_deserialize")]
    pub modrinth_page_project_type: ModrinthProjectType,
    #[serde(default = "default_curseforge_class_id", deserialize_with = "schema::try_deserialize")]
    pub curseforge_page_class_id: CurseforgeClassId,

    // Page preferences
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub home_quick_play_showing_servers: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_quick_play_showing_servers: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_quick_play_favourites_only: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub modrinth_show_categories: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub modrinth_show_sort_options: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub modrinth_filter_loaders: Vec<Loader>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub modrinth_filter_categories: BTreeSet<String>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub modrinth_sort_option: ModrinthSearchIndex,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub modrinth_project_show_gallery: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub skins_favourites_only: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub sync_groups_expanded: FxHashMap<Arc<str>, bool>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub log_severity_filter: LogSeverityFilter,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instances_tag_filter: InstanceTagFilter,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub instance_content_expanded: FxHashMap<SharedString, FxHashMap<String, Arc<str>>>,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub settings_page: Option<SharedString>,

    // Window options
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub hide_main_window_on_launch: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub live_game_output_display: LiveGameOutputDisplay,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub quit_on_main_closed: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub use_os_titlebar: bool,

    // Privacy options
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub hide_usernames: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub hide_skins: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub hide_server_addresses: bool,

    // Skins page
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub collapse_capes_in_skins_page: bool,
    #[serde(default, deserialize_with = "schema::try_deserialize")]
    pub skin_list_sort_desc: bool,
    #[serde(default = "schema::default_true", deserialize_with = "schema::try_deserialize")]
    pub skin_list_show_3d: bool,
    #[serde(default = "default_zoom", deserialize_with = "schema::try_deserialize")]
    pub player_model_zoom: i32,
}

/// The base theme entry that means "Aurora's own theme for the current mode".
pub const DEFAULT_THEME: &'static str = "Aurora";

#[cfg(windows)]
pub const DEFAULT_FONT: &'static str = "Inter 24pt 24pt";
#[cfg(not(windows))]
pub const DEFAULT_FONT: &'static str = "Inter 24pt";

pub const DEFAULT_FONT_SIZE: i32 = 16;

impl InterfaceConfig {
    pub fn set_active_theme(&mut self, theme: SharedString) {
        if theme == DEFAULT_THEME {
            self.active_theme = None;
        } else {
            self.active_theme = Some(theme);
        }
    }

    pub fn set_font_family(&mut self, font_family: SharedString) {
        if font_family == DEFAULT_FONT {
            self.font_family = None;
        } else {
            self.font_family = Some(font_family);
        }
    }

    pub fn set_font_size(&mut self, font_size: i32) {
        if font_size == DEFAULT_FONT_SIZE {
            self.font_size = None;
        } else {
            self.font_size = Some(font_size);
        }
    }

    pub fn is_favourite_server(&self, ip: &str) -> bool {
        let key = ip.trim().to_ascii_lowercase();
        !key.is_empty() && self.favourite_servers.contains(&key)
    }

    pub fn toggle_favourite_server(&mut self, ip: &str) -> bool {
        let key = ip.trim().to_ascii_lowercase();
        if key.is_empty() {
            return false;
        }
        let favourites = Arc::make_mut(&mut self.favourite_servers);
        if !favourites.remove(&key) {
            favourites.insert(key);
            true
        } else {
            false
        }
    }

    pub fn is_instance_pinned(&self, name: &str) -> bool {
        self.pinned_instances.contains(name)
    }

    pub fn toggle_instance_pinned(&mut self, name: &str) -> bool {
        if !self.pinned_instances.remove(name) {
            self.pinned_instances.insert(name.to_owned());
            true
        } else {
            false
        }
    }

    pub fn tags_for_instance(&self, name: &str) -> &[String] {
        self.instance_tags.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn set_instance_tags(&mut self, name: &str, tags: Vec<String>) {
        let mut cleaned = Vec::new();
        for raw in tags {
            let tag = raw.trim();
            if !tag.is_empty()
                && tag.len() <= 32
                && !cleaned.iter().any(|existing: &String| existing.eq_ignore_ascii_case(tag))
            {
                cleaned.push(tag.to_owned());
            }
        }
        if cleaned.is_empty() {
            self.instance_tags.remove(name);
        } else {
            self.instance_tags.insert(name.to_owned(), cleaned);
        }
    }

    pub(crate) fn move_instance_metadata(from: &str, to: &str, cx: &mut App) {
        let config = Self::get(cx);
        if !config.is_instance_pinned(from)
            && !config.instance_tags.contains_key(from)
            && !config.instance_content_expanded.contains_key(from)
        {
            return;
        }
        let config = Self::get_mut(cx);
        if config.pinned_instances.remove(from) {
            config.pinned_instances.insert(to.to_owned());
        }
        if let Some(tags) = config.instance_tags.remove(from) {
            config.instance_tags.insert(to.to_owned(), tags);
        }
        if let Some(expanded) = config.instance_content_expanded.remove(from) {
            config.instance_content_expanded.insert(to.into(), expanded);
        }
    }

    pub(crate) fn remove_instance_metadata(name: &str, cx: &mut App) {
        let config = Self::get(cx);
        if config.is_instance_pinned(name)
            || config.instance_tags.contains_key(name)
            || config.instance_content_expanded.contains_key(name)
        {
            let config = Self::get_mut(cx);
            config.pinned_instances.remove(name);
            config.instance_tags.remove(name);
            config.instance_content_expanded.remove(name);
        }
    }

    pub fn is_skin_favourite(&self, key: &str) -> bool {
        self.favourite_skins.contains(key)
    }

    pub fn toggle_skin_favourite(&mut self, key: &str) -> bool {
        if !self.favourite_skins.remove(key) {
            self.favourite_skins.insert(key.to_owned());
            true
        } else {
            false
        }
    }

    pub fn skin_name(&self, key: &str) -> Option<&str> {
        self.skin_names.get(key).map(String::as_str)
    }

    pub fn set_skin_name(&mut self, key: &str, name: Option<String>) {
        let cleaned = name.map(|s| s.trim().chars().take(48).collect::<String>());
        match cleaned {
            Some(value) if !value.is_empty() => {
                self.skin_names.insert(key.to_owned(), value);
            },
            _ => {
                self.skin_names.remove(key);
            },
        }
    }

    pub fn apply_theme(cx: &mut App, log: bool) {
        let appearance = cx.window_appearance();
        cx.update_global::<InterfaceConfigHolder, _>(|holder, cx| {
            let aurora_theme = crate::aurora_ui::theme::builtin_theme(holder.config.theme_mode.resolve(appearance));
            let registry = gpui_component::ThemeRegistry::global(cx);
            let theme_config = if let Some(active_theme) = &holder.config.active_theme {
                if let Some(theme_config) = registry.themes().get(active_theme).cloned() {
                    theme_config
                } else {
                    if log {
                        log::warn!("Unable to find theme with name {}, using default theme", active_theme);
                    }
                    aurora_theme
                }
            } else {
                aurora_theme
            };

            let theme = gpui_component::Theme::global_mut(cx);

            theme.apply_config(&theme_config);

            theme.font_family = holder.config.font_family.clone().unwrap_or(SharedString::new_static(DEFAULT_FONT));
            theme.font_size = gpui::px(holder.config.font_size.unwrap_or(DEFAULT_FONT_SIZE).clamp(8, 32) as f32);
            theme.scrollbar_mode = gpui_component::scroll::ScrollbarMode::Always;

            let theme_color = holder.config.theme_color.as_deref().and_then(crate::aurora_ui::theme::parse_theme_color);
            let default_color = crate::aurora_ui::theme::parse_theme_color(crate::aurora_ui::theme::DEFAULT_THEME_COLOR);
            if let Some(color) = theme_color.or(default_color) {
                crate::aurora_ui::theme::apply(theme, color);
            }
        });
        // Radius and accent changes must also reach the base layer (scrollbars, resize handles).
        gpui_component::Theme::sync_base(cx);
        // Scrollbars always show, so a clipped list reads as scrollable.
        gpui_component::Theme::set_scrollbar_mode(gpui_component::scroll::ScrollbarMode::Always, cx);
        cx.refresh_windows();
    }
}

/// Dark or light Aurora theme, or whichever the system uses. Only applies while no custom base theme is chosen.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, strum::EnumIter)]
#[serde(rename_all = "lowercase")]
pub enum AuroraThemeMode {
    #[default]
    Dark,
    Light,
    Auto,
}

impl AuroraThemeMode {
    pub fn resolve(self, appearance: gpui::WindowAppearance) -> gpui_component::ThemeMode {
        match self {
            AuroraThemeMode::Dark => gpui_component::ThemeMode::Dark,
            AuroraThemeMode::Light => gpui_component::ThemeMode::Light,
            AuroraThemeMode::Auto => match appearance {
                gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight => gpui_component::ThemeMode::Light,
                gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark => gpui_component::ThemeMode::Dark,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, strum::EnumIter)]
#[serde(rename_all = "lowercase")]
pub enum LiveGameOutputDisplay {
    #[default]
    TabOnInstancePage,
    SeparateWindow,
    Hidden,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, strum::EnumIter)]
#[serde(rename_all = "lowercase")]
pub enum InstanceContentSortKey {
    #[default]
    Name,
    ModId,
    Filename,
    ModifiedTime,
    FileSize,
}

impl InstanceContentSortKey {
    pub fn name(self) -> DropdownName {
        match self {
            InstanceContentSortKey::Name => DropdownName::translated(t::instance::content::sort_key::name),
            InstanceContentSortKey::ModId => DropdownName::translated(t::instance::content::sort_key::mod_id),
            InstanceContentSortKey::Filename => DropdownName::translated(t::instance::content::sort_key::filename),
            InstanceContentSortKey::ModifiedTime => DropdownName::translated(t::instance::content::sort_key::modified_time),
            InstanceContentSortKey::FileSize => DropdownName::translated(t::instance::content::sort_key::filesize),
        }
    }

    pub fn compare(self, a: &InstanceContentSummary, b: &InstanceContentSummary) -> Ordering {
        match self {
            InstanceContentSortKey::Name => {
                let name_a = a.content_summary.name.as_deref().or(a.content_summary.id.as_deref()).unwrap_or(&*a.filename);
                let name_b = b.content_summary.name.as_deref().or(b.content_summary.id.as_deref()).unwrap_or(&*b.filename);
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::ModId => {
                let name_a = a.content_summary.id.as_deref().or(a.content_summary.name.as_deref()).unwrap_or(&*a.filename);
                let name_b = b.content_summary.id.as_deref().or(b.content_summary.name.as_deref()).unwrap_or(&*b.filename);
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::Filename => {
                let name_a = &*a.filename;
                let name_b = &*b.filename;
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::ModifiedTime => {
                a.modified_unix_ms.cmp(&b.modified_unix_ms).reverse()
            },
            InstanceContentSortKey::FileSize => {
                a.content_summary.filesize.unwrap_or(0).cmp(&b.content_summary.filesize.unwrap_or(0)).reverse()
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum PreferredAddContentSource {
    #[default]
    Modrinth,
    CurseForge,
    File,
}

fn default_zoom() -> i32 {
    100
}

fn default_modrinth_project_type() -> ModrinthProjectType {
    ModrinthProjectType::Mod
}

fn default_curseforge_class_id() -> CurseforgeClassId {
    CurseforgeClassId::Mod
}

impl Default for InterfaceConfig {
    fn default() -> Self {
        Self {
            language: Default::default(),
            active_theme: Default::default(),
            font_family: None,
            font_size: None,
            theme_color: None,
            theme_mode: Default::default(),
            show_advanced_customization: false,
            main_window_bounds: Default::default(),
            main_page: Default::default(),
            page_path: Default::default(),
            sidebar_width: Default::default(),
            show_sidebar_icons: true,
            home_instance: None,
            quick_delete_mods: Default::default(),
            quick_delete_instance: Default::default(),
            preferred_add_content_source: Default::default(),
            instance_mods_sort_key: Default::default(),
            instance_mods_sort_enabled_first: Default::default(),
            instance_resourcepacks_sort_key: Default::default(),
            instance_resourcepacks_sort_enabled_first: Default::default(),
            instance_shaders_sort_key: Default::default(),
            instance_shaders_sort_enabled_first: Default::default(),
            content_install_latest: true,
            content_filter_version: Default::default(),
            modrinth_page_project_type: default_modrinth_project_type(),
            curseforge_page_class_id: default_curseforge_class_id(),
            hide_main_window_on_launch: false,
            live_game_output_display: LiveGameOutputDisplay::default(),
            quit_on_main_closed: false,
            use_os_titlebar: false,
            hide_server_addresses: false,
            hide_usernames: false,
            hide_skins: false,
            show_snapshots_in_create_instance: Default::default(),
            offered_aurora2_import: false,
            instances_view_mode: Default::default(),
            instance_group_order: Vec::new(),
            instance_groups_closed: Default::default(),
            instance_subpage: Default::default(),
            playtime_range: PlaytimeRange::default(),
            favourite_servers: Arc::default(),
            pinned_instances: FxHashSet::default(),
            instance_tags: FxHashMap::default(),
            favourite_skins: FxHashSet::default(),
            skin_names: FxHashMap::default(),
            collapse_capes_in_skins_page: false,
            skin_list_sort_desc: false,
            skin_list_show_3d: true,
            player_model_zoom: default_zoom(),
            home_quick_play_showing_servers: false,
            instance_quick_play_showing_servers: false,
            instance_quick_play_favourites_only: false,
            modrinth_show_categories: false,
            modrinth_show_sort_options: false,
            modrinth_filter_loaders: Vec::new(),
            modrinth_filter_categories: BTreeSet::new(),
            modrinth_sort_option: ModrinthSearchIndex::default(),
            modrinth_project_show_gallery: false,
            skins_favourites_only: false,
            sync_groups_expanded: FxHashMap::default(),
            log_severity_filter: LogSeverityFilter::default(),
            instances_tag_filter: InstanceTagFilter::default(),
            instance_content_expanded: FxHashMap::default(),
            settings_page: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum WindowBounds {
    #[default]
    Inherit,
    Windowed {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    Maximized {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    Fullscreen {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaytimeRange {
    #[default]
    Last7Days,
    Last30Days,
    AllTime,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, strum::EnumIter)]
#[serde(rename_all = "lowercase")]
pub enum InstancesViewMode {
    #[default]
    Cards,
    List,
}

impl InstancesViewMode {
    pub fn name(self) -> DropdownName {
        match self {
            InstancesViewMode::Cards => DropdownName::translated(t::common::layout::cards),
            InstancesViewMode::List => DropdownName::translated(t::common::layout::list),
        }
    }
}

impl InterfaceConfig {
    pub fn init(cx: &mut App, path: Arc<Path>) {
        let config = try_read_json(&path);
        let (save_queue, mut requests) = mpsc::unbounded_channel::<(Vec<u8>, oneshot::Sender<()>)>();
        let save_worker = cx.background_spawn(async move {
            while let Some((bytes, finished)) = requests.recv().await {
                if let Err(error) = write_safe(&path, &bytes) {
                    log::warn!("Failed to save interface settings: {error}");
                }
                let _ = finished.send(());
            }
        });
        cx.set_global(InterfaceConfigHolder {
            config,
            write_task: None,
            save_queue,
            _save_worker: save_worker,
        });
    }

    pub fn get(cx: &App) -> &Self {
        &cx.global::<InterfaceConfigHolder>().config
    }

    pub fn force_save(cx: &mut App) -> impl Future<Output = ()> + use<> {
        let finished = cx.global_mut::<InterfaceConfigHolder>().queue_save();
        async move {
            if let Some(finished) = finished {
                let _ = finished.await;
            }
        }
    }

    pub fn get_mut(cx: &mut App) -> &mut Self {
        if cx.global::<InterfaceConfigHolder>().write_task.is_none() {
            let task = cx.spawn(async |app| {
                app.background_executor().timer(Duration::from_secs(5)).await;
                _ = app.update_global::<InterfaceConfigHolder, _>(|holder, _| {
                    let _ = holder.queue_save();
                });
            });

            let holder = cx.global_mut::<InterfaceConfigHolder>();
            holder.write_task = Some(task);
            &mut holder.config
        } else {
            &mut cx.global_mut::<InterfaceConfigHolder>().config
        }
    }
}

impl InterfaceConfigHolder {
    fn queue_save(&mut self) -> Option<oneshot::Receiver<()>> {
        self.write_task = None;
        let bytes = serde_json::to_vec(&self.config).ok()?;
        let (reply, finished) = oneshot::channel();
        self.save_queue.send((bytes, reply)).ok()?;
        Some(finished)
    }
}

/// Reads a JSON settings file, falling back to defaults. A file that exists but cannot be read or parsed is moved
/// aside to `<name>.corrupt-<timestamp>` first, so the defaults saved later never silently destroy it.
pub(crate) fn try_read_json<T: std::fmt::Debug + Default + for <'de> Deserialize<'de>>(path: &Path) -> T {
    let error = match std::fs::read(path) {
        Ok(data) => match serde_json::from_slice(&data) {
            Ok(value) => return value,
            Err(error) => error.to_string(),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(error) => error.to_string(),
    };

    let mut backup = path.to_path_buf();
    backup.add_extension(format!("corrupt-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    match std::fs::rename(path, &backup) {
        Ok(()) => log::warn!(
            "Could not load {}: {error}. Moved it to {} and using defaults",
            path.display(),
            backup.display()
        ),
        Err(rename_error) => log::warn!(
            "Could not load {}: {error}. Using defaults; moving it aside also failed: {rename_error}",
            path.display()
        ),
    }
    T::default()
}

pub(crate) fn write_safe(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut temp = path.to_path_buf();
    temp.add_extension(format!("{}", rand::thread_rng().next_u32()));
    temp.add_extension("new");

    let mut temp_file = std::fs::File::create(&temp)?;

    temp_file.write_all(content)?;
    temp_file.flush()?;
    temp_file.sync_all()?;

    drop(temp_file);

    if let Err(err) = std::fs::rename(&temp, path) {
        _ = std::fs::remove_file(&temp);
        return Err(err);
    }

    Ok(())
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn loads_interface_preferences_written_before_aurora_extras() {
        let config: InterfaceConfig = serde_json::from_str(r#"{"sidebar_width":216,"skin_list_sort_desc":true}"#).unwrap();
        assert_eq!(config.sidebar_width, 216.0);
        assert!(config.skin_list_sort_desc);
        assert_eq!(config.playtime_range, PlaytimeRange::Last7Days);
        assert!(!config.is_favourite_server("example.com"));
        assert!(!config.is_instance_pinned("Example"));
        assert!(config.tags_for_instance("Example").is_empty());
        assert!(!config.is_skin_favourite("skin_key"));
        assert_eq!(config.skin_name("skin_key"), None);
    }

    #[::core::prelude::v1::test]
    fn corrupt_settings_are_moved_aside_before_using_defaults() {
        let dir = std::env::temp_dir().join(format!("aurora-interface-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("interface.json");

        // A missing file is simply the defaults.
        let config: InterfaceConfig = try_read_json(&path);
        assert_eq!(config.sidebar_width, InterfaceConfig::default().sidebar_width);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        std::fs::write(&path, b"{\"sidebar_width\": 216, truncated").unwrap();
        let config: InterfaceConfig = try_read_json(&path);
        assert_eq!(config.sidebar_width, InterfaceConfig::default().sidebar_width);
        assert!(!path.exists());
        let backups: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert_eq!(backups.len(), 1);
        let backup_name = backups[0].file_name().unwrap().to_str().unwrap().to_owned();
        assert!(backup_name.starts_with("interface.json.corrupt-"), "{backup_name}");
        assert_eq!(std::fs::read(&backups[0]).unwrap(), b"{\"sidebar_width\": 216, truncated");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn loads_defaults_for_missing_page_preferences() {
        let config: InterfaceConfig = serde_json::from_str(r#"{"sidebar_width":216}"#).unwrap();
        assert_eq!(config.sidebar_width, 216.0);
        assert!(!config.home_quick_play_showing_servers);
        assert!(!config.instance_quick_play_showing_servers);
        assert!(!config.instance_quick_play_favourites_only);
        assert!(!config.modrinth_show_categories);
        assert!(!config.modrinth_show_sort_options);
        assert!(config.modrinth_filter_loaders.is_empty());
        assert!(config.modrinth_filter_categories.is_empty());
        assert_eq!(config.modrinth_sort_option, ModrinthSearchIndex::default());
        assert!(!config.modrinth_project_show_gallery);
        assert!(!config.skins_favourites_only);
        assert!(config.sync_groups_expanded.is_empty());
        assert_eq!(config.log_severity_filter, LogSeverityFilter::default());
        assert_eq!(config.instances_tag_filter, InstanceTagFilter::default());
        assert!(config.instance_content_expanded.is_empty());
        assert_eq!(config.settings_page, None);
    }

    #[::core::prelude::v1::test]
    fn round_trips_page_preferences() {
        let config = InterfaceConfig {
            home_quick_play_showing_servers: true,
            instance_quick_play_showing_servers: true,
            instance_quick_play_favourites_only: true,
            modrinth_show_categories: true,
            modrinth_show_sort_options: true,
            modrinth_filter_loaders: vec![Loader::Fabric, Loader::NeoForge],
            modrinth_filter_categories: ["technology".to_owned(), "utility".to_owned()].into_iter().collect(),
            modrinth_sort_option: ModrinthSearchIndex::Newest,
            modrinth_project_show_gallery: true,
            skins_favourites_only: true,
            sync_groups_expanded: [(Arc::from("group-a"), true), (Arc::from("group-b"), false)].into_iter().collect(),
            log_severity_filter: LogSeverityFilter::Warn,
            instances_tag_filter: InstanceTagFilter::Tag("Modded".into()),
            instance_content_expanded: [(
                SharedString::from("Example"),
                [("mods".into(), Arc::from("pack.mrpack"))].into_iter().collect(),
            )]
            .into_iter()
            .collect(),
            settings_page: Some("appearance".into()),
            ..Default::default()
        };
        let serialized = serde_json::to_vec(&config).unwrap();
        let restored: InterfaceConfig = serde_json::from_slice(&serialized).unwrap();
        assert_eq!(restored.home_quick_play_showing_servers, config.home_quick_play_showing_servers);
        assert_eq!(restored.instance_quick_play_showing_servers, config.instance_quick_play_showing_servers);
        assert_eq!(restored.instance_quick_play_favourites_only, config.instance_quick_play_favourites_only);
        assert_eq!(restored.modrinth_show_categories, config.modrinth_show_categories);
        assert_eq!(restored.modrinth_show_sort_options, config.modrinth_show_sort_options);
        assert_eq!(restored.modrinth_filter_loaders, config.modrinth_filter_loaders);
        assert_eq!(restored.modrinth_filter_categories, config.modrinth_filter_categories);
        assert_eq!(restored.modrinth_sort_option, config.modrinth_sort_option);
        assert_eq!(restored.modrinth_project_show_gallery, config.modrinth_project_show_gallery);
        assert_eq!(restored.skins_favourites_only, config.skins_favourites_only);
        assert_eq!(restored.sync_groups_expanded, config.sync_groups_expanded);
        assert_eq!(restored.log_severity_filter, config.log_severity_filter);
        assert_eq!(restored.instances_tag_filter, config.instances_tag_filter);
        assert_eq!(restored.instance_content_expanded, config.instance_content_expanded);
        assert_eq!(restored.settings_page, config.settings_page);
    }
}
