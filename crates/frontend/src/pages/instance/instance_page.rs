use bridge::{
    handle::BackendHandle,
    instance::{ContentFolder, InstanceID, InstanceStatus},
    message::MessageToBackend,
};
use gpui::{prelude::*, *};
use gpui_component::{
    WindowExt, button::{Button, ButtonVariants}, h_flex, v_flex
};
use serde::{Deserialize, Serialize};

use crate::{
    entity::{DataEntities, instance::InstanceEntry}, game_output::GameOutputRoot, icon::PandoraIcon, interface_config::InterfaceConfig, pages::{instance::{content_subpage::InstanceContentSubpage, logs_subpage::InstanceLogsSubpage, quickplay_subpage::{InstanceQuickplaySubpage, QuickplayLayout}, screenshots_subpage::InstanceScreenshotsSubpage, settings_subpage::InstanceSettingsSubpage}, page::Page}, root
};

use super::content_subpage::ContentType;

pub struct InstancePage {
    data: DataEntities,
    pub instance: Entity<InstanceEntry>,
    subpage: InstanceSubpage,
}

impl InstancePage {
    pub fn new(instance_id: InstanceID, data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let instance = data.instances.read(cx).entries.get(&instance_id).unwrap().clone();

        let instance_subpage = InterfaceConfig::get(cx).instance_subpage;
        let subpage = instance_subpage.create(&instance, data, data.backend_handle.clone(), window, cx);

        let subpage = subpage.unwrap_or_else(|| {
            InterfaceConfig::get_mut(cx).instance_subpage = InstanceSubpageType::Quickplay;
            InstanceSubpageType::Quickplay.create(&instance, data, data.backend_handle.clone(), window, cx).unwrap()
        });

        Self {
            data: data.clone(),
            instance,
            subpage,
        }
    }
}

/// An instance's status-dependent main action: Play, Starting, Stopping, or Kill plus "start again". Shared by the
/// instance page and Home.
pub fn status_actions(instance: &InstanceEntry, data: &DataEntities, cx: &App) -> AnyElement {
    use crate::aurora_ui::{components::{ActionKind, action_button}, tokens::{CONTROL_LG, SPACE_2}};

    let id = instance.id;
    let name = instance.name.clone();
    let data = data.clone();

    match instance.status {
        InstanceStatus::NotRunning => action_button("start_instance", ActionKind::Primary, CONTROL_LG, cx)
            .child(PandoraIcon::PlayFilled)
            .child(t::aurora::play())
            .on_click(move |_, window, cx| {
                root::start_instance(id, name.clone(), None, &data, window, cx);
            })
            .into_any_element(),
        InstanceStatus::Launching => action_button("launching", ActionKind::Neutral, CONTROL_LG, cx)
            .child(PandoraIcon::Loader)
            .child(t::instance::start::starting())
            .into_any_element(),
        InstanceStatus::Stopping => action_button("stopping", ActionKind::Danger, CONTROL_LG, cx)
            .child(PandoraIcon::Loader)
            .child(t::instance::start::stopping())
            .on_click({
                let backend_handle = data.backend_handle.clone();
                move |_, _, _| backend_handle.send(MessageToBackend::KillInstance { id })
            })
            .into_any_element(),
        InstanceStatus::Running => h_flex()
            .gap(SPACE_2)
            .child(action_button("kill_instance", ActionKind::Danger, CONTROL_LG, cx)
                .child(PandoraIcon::Close)
                .child(t::instance::kill_instance())
                .on_click({
                    let backend_handle = data.backend_handle.clone();
                    move |_, _, _| backend_handle.send(MessageToBackend::KillInstance { id })
                }))
            .child(action_button("start_again", ActionKind::Neutral, CONTROL_LG, cx)
                .child(PandoraIcon::Play)
                .on_click(move |_, window, cx| {
                    let name = name.clone();
                    let data = data.clone();
                    window.open_dialog(cx, move |dialog, _, _| {
                        dialog.title(t::instance::already_running::title())
                            .overlay_closable(false)
                            .flex()
                            .line_height(rems(1.2))
                            .child(t::instance::already_running::body())
                            .child(div().h_2())
                            .child(t::instance::already_running::body2())
                            .footer(h_flex()
                                .gap_2()
                                .w_full()
                                .child(Button::new("cancel")
                                    .label(t::common::cancel())
                                    .on_click(|_, window, cx| window.close_dialog(cx))
                                    .flex_grow(1.0))
                                .child(Button::new("ok")
                                    .primary()
                                    .label(t::instance::already_running::start_anyway())
                                    .on_click({
                                        let name = name.clone();
                                        let data = data.clone();
                                        move |_, window, cx| {
                                            window.close_dialog(cx);
                                            root::start_instance(id, name.clone(), None, &data, window, cx);
                                        }
                                    })))
                    })
                }))
            .into_any_element(),
    }
}

/// An instance's version chips: Minecraft and the loader, then the installed Aurora Client and Ephemera in the theme
/// color. Loads the mods list, which the Aurora chips need, even when the Mods tab is closed.
pub fn instance_chips(entry: &InstanceEntry, cx: &App) -> Div {
    use crate::aurora_ui::{components, tokens::SPACE_1};

    entry.content_states.observe(ContentFolder::Mods);
    let configuration = &entry.configuration;
    let loader = match configuration.preferred_loader_version {
        Some(version) => format!("{} {version}", configuration.loader.pretty_name()),
        None => configuration.loader.pretty_name().to_owned(),
    };
    let managed: Vec<String> = entry.content[ContentFolder::Mods]
        .read(cx)
        .as_ref()
        .map(|mods| {
            mods.iter()
                .filter(|summary| summary.enabled)
                .filter_map(|summary| {
                    let name = match summary.content_summary.id.as_deref()? {
                        "aurora" => "Aurora",
                        "ephemera" => "Ephemera",
                        _ => return None,
                    };
                    let version = &*summary.content_summary.version_str;
                    Some(format!("{name} {}", version.strip_prefix('v').unwrap_or(version)))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut chips = h_flex()
        .flex_wrap()
        .gap(SPACE_1)
        .child(components::chip(configuration.minecraft_version.as_str().to_owned(), false, cx))
        .child(components::chip(loader, false, cx));
    for label in managed {
        chips = chips.child(components::chip(label, true, cx));
    }
    chips
}

impl InstancePage {
    /// The header card: icon, name, version facts, Aurora-managed mods and the actions.
    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::aurora_ui::{components::{self, ActionKind, action_button}, tokens::*};

        let entry = self.instance.read(cx).clone();
        let chips = instance_chips(&entry, cx);

        let open_folder = action_button("open_dot_minecraft", ActionKind::Neutral, CONTROL_LG, cx)
            .w(CONTROL_LG)
            .px_0()
            .child(PandoraIcon::FolderOpen)
            .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new(t::instance::open_folder()).build(window, cx))
            .on_click({
                let dot_minecraft = entry.dot_minecraft_folder.clone();
                move |_, window, cx| crate::open_folder(&dot_minecraft, window, cx)
            });

        let restore_points = action_button("instance_restore_points", ActionKind::Neutral, CONTROL_LG, cx)
            .w(CONTROL_LG)
            .px_0()
            .child(PandoraIcon::Clock)
            .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new(t::aurora::restore_points_title()).build(window, cx))
            .on_click({
                let (id, backend_handle) = (entry.id, self.data.backend_handle.clone());
                move |_, window, cx| {
                    crate::modals::restore_points::open_restore_points_modal(id, backend_handle.clone(), window, cx)
                }
            });
        let benchmark = action_button("instance_benchmark", ActionKind::Neutral, CONTROL_LG, cx)
            .w(CONTROL_LG)
            .px_0()
            .child(PandoraIcon::ChartNoAxesCombined)
            .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new(t::aurora::benchmark_title()).build(window, cx))
            .on_click({
                let (id, backend_handle) = (entry.id, self.data.backend_handle.clone());
                move |_, window, cx| crate::modals::benchmark::open_benchmark_modal(id, backend_handle.clone(), window, cx)
            });

        components::card(cx)
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(SPACE_3)
            .child(
                h_flex()
                    .flex_grow(1.0)
                    .flex_basis(INSTANCE_TILE_WIDTH)
                    .min_w_0()
                    .gap(SPACE_3)
                    .child(crate::ui::instance_icon(&entry, ICON_HERO, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(SPACE_2)
                            .child(
                                div().text_xl().font_weight(FontWeight::SEMIBOLD).truncate().child(entry.name.clone()),
                            )
                            .child(chips),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(SPACE_3)
                    .child(restore_points)
                    .child(benchmark)
                    .child(open_folder)
                    .child(status_actions(&entry, &self.data, cx)),
            )
    }
}

impl Page for InstancePage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Play and the folder button live in the header card (Aurora design).
        div()
    }

    fn scrollable(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for InstancePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let instance_subpage = InterfaceConfig::get(cx).instance_subpage;
        if instance_subpage != self.subpage.page_type() {
            let subpage = instance_subpage.create(&self.instance, &self.data, self.data.backend_handle.clone(), window, cx);

            self.subpage = subpage.unwrap_or_else(|| {
                InterfaceConfig::get_mut(cx).instance_subpage = InstanceSubpageType::Quickplay;
                InstanceSubpageType::Quickplay.create(&self.instance, &self.data, self.data.backend_handle.clone(), window, cx).unwrap()
            });
        }

        let entry = self.instance.read(cx);
        let show_live_game_output = entry.live_game_output.is_some();

        // Update live game output
        if let InstanceSubpage::LiveGameOutput(current_output) = &self.subpage
            && let Some(desired_output) = &entry.live_game_output
            && current_output != desired_output
        {
            self.subpage = InstanceSubpage::LiveGameOutput(desired_output.clone());
        }

        let mut tabs = vec![
            (t::aurora::overview(), InstanceSubpageType::Quickplay),
            (t::instance::content::mods(), InstanceSubpageType::Mods),
            (t::aurora::resource_packs(), InstanceSubpageType::ResourcePacks),
            (t::instance::content::shaders(), InstanceSubpageType::Shaders),
            (t::aurora::worlds_and_servers(), InstanceSubpageType::Worlds),
            (t::aurora::screenshots(), InstanceSubpageType::Screenshots),
            (t::instance::logs::title(), InstanceSubpageType::Logs),
            (t::settings::title(), InstanceSubpageType::Settings),
        ];
        if show_live_game_output {
            tabs.push((t::instance::live_game_output(), InstanceSubpageType::LiveGameOutput));
        }

        use crate::aurora_ui::{
            components,
            tokens::{INSTANCE_PAGE_MIN_HEIGHT, SPACE_3},
        };
        use gpui_component::scroll::ScrollableElement;
        let selected = self.subpage.page_type();
        let mut tab_strip = components::page_tab_bar(cx);
        for (label, page_type) in tabs {
            tab_strip = tab_strip.child(components::page_tab(label, label, page_type == selected, cx)
                .on_click(move |_, _, cx| InterfaceConfig::get_mut(cx).instance_subpage = page_type));
        }

        let page = v_flex()
            .size_full()
            .min_h(INSTANCE_PAGE_MIN_HEIGHT)
            .p(SPACE_3)
            .gap(SPACE_3)
            .child(self.header(cx))
            .child(tab_strip)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .opacity(crate::aurora_ui::motion::reveal(&selected, window, cx))
                    .child(self.subpage.clone().into_any_element()),
            );
        v_flex().size_full().child(page).overflow_y_scrollbar()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceSubpageType {
    #[default]
    Quickplay,
    Logs,
    Mods,
    Worlds,
    Screenshots,
    ResourcePacks,
    Shaders,
    Settings,
    LiveGameOutput,
}

impl InstanceSubpageType {
    pub fn create(
        self,
        instance: &Entity<InstanceEntry>,
        data: &DataEntities,
        backend_handle: BackendHandle,
        window: &mut gpui::Window,
        cx: &mut App
    ) -> Option<InstanceSubpage> {
        Some(match self {
            InstanceSubpageType::Quickplay => InstanceSubpage::Quickplay(cx.new(|cx| {
                InstanceQuickplaySubpage::new(instance, data, QuickplayLayout::Overview, window, cx)
            })),
            InstanceSubpageType::Worlds => InstanceSubpage::Worlds(cx.new(|cx| {
                InstanceQuickplaySubpage::new(instance, data, QuickplayLayout::Worlds, window, cx)
            })),
            InstanceSubpageType::Screenshots => InstanceSubpage::Screenshots(cx.new(|cx| {
                InstanceScreenshotsSubpage::new(instance, window, cx)
            })),
            InstanceSubpageType::Logs => InstanceSubpage::Logs(cx.new(|cx| {
                InstanceLogsSubpage::new(instance, data, backend_handle, window, cx)
            })),
            InstanceSubpageType::Mods => InstanceSubpage::Mods(cx.new(|cx| {
                InstanceContentSubpage::new(instance, ContentType::Mods, data, backend_handle, window, cx)
            })),
            InstanceSubpageType::ResourcePacks => InstanceSubpage::ResourcePacks(cx.new(|cx| {
                InstanceContentSubpage::new(instance, ContentType::ResourcePacks, data, backend_handle, window, cx)
            })),
            InstanceSubpageType::Shaders => InstanceSubpage::Shaders(cx.new(|cx| {
                InstanceContentSubpage::new(instance, ContentType::Shaders, data, backend_handle, window, cx)
            })),
            InstanceSubpageType::Settings => InstanceSubpage::Settings(cx.new(|cx| {
                InstanceSettingsSubpage::new(instance, data, backend_handle, window, cx)
            })),
            InstanceSubpageType::LiveGameOutput => {
                if let Some(game_output) = instance.read(cx).live_game_output.clone() {
                    InstanceSubpage::LiveGameOutput(game_output)
                } else {
                    return None;
                }
            },
        })
    }
}

#[derive(Clone)]
pub enum InstanceSubpage {
    Quickplay(Entity<InstanceQuickplaySubpage>),
    Worlds(Entity<InstanceQuickplaySubpage>),
    Screenshots(Entity<InstanceScreenshotsSubpage>),
    Logs(Entity<InstanceLogsSubpage>),
    Mods(Entity<InstanceContentSubpage>),
    ResourcePacks(Entity<InstanceContentSubpage>),
    Shaders(Entity<InstanceContentSubpage>),
    Settings(Entity<InstanceSettingsSubpage>),
    LiveGameOutput(Entity<GameOutputRoot>),
}

impl InstanceSubpage {
    pub fn page_type(&self) -> InstanceSubpageType {
        match self {
            InstanceSubpage::Quickplay(_) => InstanceSubpageType::Quickplay,
            InstanceSubpage::Worlds(_) => InstanceSubpageType::Worlds,
            InstanceSubpage::Screenshots(_) => InstanceSubpageType::Screenshots,
            InstanceSubpage::Logs(_) => InstanceSubpageType::Logs,
            InstanceSubpage::Mods(_) => InstanceSubpageType::Mods,
            InstanceSubpage::ResourcePacks(_) => InstanceSubpageType::ResourcePacks,
            InstanceSubpage::Shaders(_) => InstanceSubpageType::Shaders,
            InstanceSubpage::Settings(_) => InstanceSubpageType::Settings,
            InstanceSubpage::LiveGameOutput(_) => InstanceSubpageType::LiveGameOutput,
        }
    }

    pub fn into_any_element(self) -> AnyElement {
        match self {
            Self::Quickplay(entity) => entity.into_any_element(),
            Self::Worlds(entity) => entity.into_any_element(),
            Self::Screenshots(entity) => entity.into_any_element(),
            Self::Logs(entity) => entity.into_any_element(),
            Self::Mods(entity) => entity.into_any_element(),
            Self::ResourcePacks(entity) => entity.into_any_element(),
            Self::Shaders(entity) => entity.into_any_element(),
            Self::Settings(entity) => entity.into_any_element(),
            Self::LiveGameOutput(entity) => entity.into_any_element(),
        }
    }
}
