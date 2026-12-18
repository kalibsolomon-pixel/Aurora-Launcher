//! Home: the launcher's dashboard, with the Client's Frozen Inlet panorama. A hero card plays the Home instance and
//! switches it; below, playtime across every instance and Quick play for recent worlds and servers from all of
//! them. It replaces Pandora's Quickplay page; an instance's own page keeps its tabs.

use std::sync::Arc;

use bridge::{
    instance::{InstanceID, InstancePlaytime, InstanceServerSummary, InstanceWorldSummary},
    message::MessageToBackend,
    serial::AtomicOptionSerial,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Sizable,
    button::Button,
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    scroll::ScrollableElement,
    tooltip::Tooltip,
    v_flex,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    aurora_ui::{
        components::{self, ActionKind, action_button},
        tokens::*,
    },
    component::quick_play::{self, LaunchTarget},
    entity::{
        DataEntities,
        instance::{InstanceAddedEvent, InstanceEntries, InstanceEntry, InstanceRemovedEvent},
    },
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    pages::{
        instance::instance_page::{instance_chips, status_actions},
        page::Page,
    },
    root,
    ui::PageType,
};

/// Rows the Quick play card shows.
const QUICK_PLAY_ROWS: usize = 6;
/// Instances the Instances card shows, most recently played first.
const INSTANCE_TILES: usize = 6;

pub struct HomePage {
    data: DataEntities,
    /// Which list the Quick play card shows.
    showing_servers: bool,
    quick_play_rows: Option<QuickPlayRows>,
    instance_snapshot: Option<(Arc<[InstanceEntry]>, InstancePlaytime)>,
    /// Load requests for each instance's worlds and servers, so Quick play can list them.
    serials: FxHashMap<InstanceID, (AtomicOptionSerial, AtomicOptionSerial)>,
    /// Re-render when an instance, its worlds or its servers change.
    observers: FxHashMap<InstanceID, [Subscription; 3]>,
    instances_dirty: bool,
    _instances_subscription: Subscription,
    /// Adding or removing an instance emits an event without notifying observers.
    _membership_subscriptions: [Subscription; 2],
}

enum QuickPlayRows {
    Servers {
        rows: Vec<(LaunchTarget, InstanceServerSummary)>,
        loading: bool,
        favourites: Arc<FxHashSet<String>>,
    },
    Worlds {
        rows: Vec<(LaunchTarget, InstanceWorldSummary)>,
        loading: bool,
    },
}

impl HomePage {
    pub fn new(data: &DataEntities, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _instances_subscription = cx.observe(&data.instances, |this, _, cx| {
            this.instance_snapshot = None;
            this.instances_dirty = true;
            this.invalidate_quick_play(cx);
        });
        let _membership_subscriptions = [
            cx.subscribe(&data.instances, |this, _, _: &InstanceAddedEvent, cx| {
                this.instance_snapshot = None;
                this.instances_dirty = true;
                this.invalidate_quick_play(cx);
            }),
            cx.subscribe(&data.instances, |this, _, _: &InstanceRemovedEvent, cx| {
                this.instance_snapshot = None;
                this.instances_dirty = true;
                this.invalidate_quick_play(cx);
            }),
        ];
        Self {
            data: data.clone(),
            showing_servers: InterfaceConfig::get(cx).home_quick_play_showing_servers,
            quick_play_rows: None,
            instance_snapshot: None,
            serials: FxHashMap::default(),
            observers: FxHashMap::default(),
            instances_dirty: true,
            _instances_subscription,
            _membership_subscriptions,
        }
    }
}

/// The instance Home plays: the one last opened or chosen if it still exists, otherwise the most recently played
/// one. Pandora's hidden quick-launch instance never counts.
pub fn home_instance(data: &DataEntities, cx: &App) -> Option<InstanceID> {
    if let Some(name) = &InterfaceConfig::get(cx).home_instance
        && let Some(id) = InstanceEntries::find_id_by_name(&data.instances, name, cx)
    {
        return Some(id);
    }
    data.instances
        .read(cx)
        .entries
        .values()
        .map(|entry| entry.read(cx))
        .filter(|entry| entry.name != schema::quickplay::INSTANCE_NAME)
        .max_by_key(|entry| entry.playtime.last_played_unix_ms.unwrap_or(i64::MIN))
        .map(|entry| entry.id)
}

impl Page for HomePage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.instances_dirty || self.instance_snapshot.is_none() {
            let entities: Vec<Entity<InstanceEntry>> = self
                .data
                .instances
                .read(cx)
                .entries
                .values()
                .filter(|entry| entry.read(cx).name != schema::quickplay::INSTANCE_NAME)
                .cloned()
                .collect();
            self.watch(&entities, cx);
            self.instances_dirty = false;
            let mut instances: Vec<InstanceEntry> = entities.iter().map(|entry| entry.read(cx).clone()).collect();
            instances.sort_by_key(|entry| std::cmp::Reverse(entry.playtime.last_played_unix_ms.unwrap_or(i64::MIN)));
            let playtime = quick_play::combined_playtime(instances.iter().map(|entry| &entry.playtime));
            self.instance_snapshot = Some((instances.into(), playtime));
        }
        let (instances, playtime) = self.instance_snapshot.as_ref().unwrap();
        let instances = instances.clone();
        let playtime = *playtime;
        let Some(home_id) = home_instance(&self.data, cx) else {
            return self.welcome(cx).into_any_element();
        };
        let Some(home) = instances.iter().find(|entry| entry.id == home_id) else {
            return self.welcome(cx).into_any_element();
        };

        v_flex()
            .size_full()
            .p(SPACE_3)
            .gap(SPACE_3)
            .child(self.hero(home, &instances, window, cx))
            .child(quick_play::dashboard(
                &playtime,
                Some(t::aurora::all_instances().into()),
                self.quick_play(&instances, window, cx),
                window,
                cx,
            ))
            .child(self.instances_card(&instances, cx))
            .overflow_y_scrollbar()
            .into_any_element()
    }
}

/// One static face from the Client's Frozen Inlet panorama. The image owns its
/// corner mask because a GPUI parent only clips children to a rectangle.
pub(crate) fn panorama() -> impl IntoElement {
    img(ImageSource::Resource(Resource::Embedded("images/frozen-inlet.jpg".into())))
        .absolute()
        .inset_0()
        .size_full()
        .rounded(CARD_RADIUS)
        .object_fit(ObjectFit::Cover)
}

impl HomePage {
    /// Observe every instance, dropping instances that went away.
    fn watch(&mut self, entities: &[Entity<InstanceEntry>], cx: &mut Context<Self>) {
        let live: FxHashSet<InstanceID> = entities.iter().map(|entry| entry.read(cx).id).collect();
        if live.len() != self.observers.len() || live.iter().any(|id| !self.observers.contains_key(id)) {
            self.instance_snapshot = None;
            self.quick_play_rows = None;
        }
        self.observers.retain(|id, _| live.contains(id));
        self.serials.retain(|id, _| live.contains(id));

        for entity in entities {
            let entry = entity.read(cx);
            let id = entry.id;
            let (worlds, servers) = (entry.worlds.clone(), entry.servers.clone());
            if !self.observers.contains_key(&id) {
                let observers = [
                    cx.observe(entity, |this, _, cx| {
                        this.instance_snapshot = None;
                        this.invalidate_quick_play(cx);
                    }),
                    cx.observe(&worlds, |this, _, cx| this.invalidate_quick_play(cx)),
                    cx.observe(&servers, |this, _, cx| this.invalidate_quick_play(cx)),
                ];
                self.observers.insert(id, observers);
            }
        }
    }

    /// The hero: the Home instance's art, name and chips, its Play button, and a switcher for the Home instance.
    fn hero(&self, home: &InstanceEntry, instances: &[InstanceEntry], window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = home.name.clone();
        let tooltip = name.clone();
        let open = div()
            .id("home-open-instance")
            .cursor_pointer()
            .hover(|style| style.underline())
            .text_2xl()
            .font_weight(FontWeight::BOLD)
            .truncate()
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .child(name.clone())
            .on_click(move |_, window, cx| {
                root::switch_page(PageType::InstancePage { name: name.clone() }, &[PageType::Instances], window, cx);
            });

        let choices: Vec<(SharedString, bool)> =
            instances.iter().map(|entry| (entry.name.clone(), entry.id == home.id)).collect();
        let switcher = Button::new("home-switch-instance")
            .small()
            .label(t::aurora::switch_instance())
            .dropdown_caret(true)
            .rounded(FIELD_RADIUS)
            .h(CONTROL_MD + SPACE_1)
            .tooltip(t::aurora::switch_instance())
            // Anchored at its right edge, so the menu opens inward from the window edge.
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for (name, selected) in &choices {
                    let name = name.clone();
                    menu = menu.item(PopupMenuItem::new(name.clone()).checked(*selected).on_click(move |_, _, cx| {
                        InterfaceConfig::get_mut(cx).home_instance = Some(name.clone());
                        cx.refresh_windows();
                    }));
                }
                menu
            });

        let heading = h_flex()
            .opacity(crate::aurora_ui::motion::reveal(&home.id, window, cx))
            .flex_grow(1.0)
            .flex_basis(INSTANCE_TILE_WIDTH)
            .min_w_0()
            .gap(SPACE_4)
            .child(crate::ui::instance_icon(home, ICON_FEATURE, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(SPACE_1)
                    .when(home.playtime.last_played_unix_ms.is_some(), |title| {
                        title.child(div().text_sm().text_color(cx.theme().muted_foreground).child(t::aurora::home_continue_playing()))
                    })
                    .child(open)
                    .child(div().pt(SPACE_2).child(instance_chips(home, cx))),
            );
        let canvas = cx.theme().background;
        div()
            .relative()
            .bg(canvas)
            .rounded(CARD_RADIUS)
            .p(SPACE_6)
            .min_h(rems(17.0))
            .border_1()
            .border_color(cx.theme().border)
            .child(panorama())
            .child(div().absolute().inset_0().rounded(CARD_RADIUS).bg(linear_gradient(
                90.0,
                linear_color_stop(canvas.opacity(0.66), 0.18),
                linear_color_stop(canvas.opacity(0.0), 0.62),
            )))
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(SPACE_4)
            .child(heading)
            .child(h_flex().gap(SPACE_2).child(div().rounded(FIELD_RADIUS).bg(cx.theme().tab_bar).child(switcher))
                .child(status_actions(home, &self.data, cx)))
    }

    /// The most recently played instances as tiles: art, name, version and time played. A tile opens its instance.
    fn instances_card(&self, instances: &[InstanceEntry], cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover, surface) = (theme.muted_foreground, theme.secondary_hover, theme.secondary);
        let ink = theme.link;
        let heading = if instances
            .iter()
            .take(INSTANCE_TILES)
            .all(|entry| entry.playtime.last_played_unix_ms.is_some())
        {
            t::aurora::instances_heading()
        } else {
            t::aurora::sidebar_your_instances()
        };
        let mut tiles: Vec<AnyElement> = instances
            .iter()
            .take(INSTANCE_TILES)
            .map(|entry| {
                let name = entry.name.clone();
                let played = if entry.playtime.total_secs > 0 {
                    t::aurora::instance_played(&quick_play::format_hours_minutes(entry.playtime.total_secs)).to_string()
                } else {
                    String::new()
                };
                let mut detail = format!(
                    "{} \u{b7} {}",
                    entry.configuration.minecraft_version,
                    entry.configuration.loader.pretty_name()
                );
                if !played.is_empty() {
                    detail.push_str(&format!(" \u{b7} {played}"));
                }
                let tooltip = format!("{name}\n{detail}");
                components::well(cx)
                    .bg(surface)
                    .rounded(CARD_RADIUS)
                    .border_1()
                    .border_color(cx.theme().border)
                    .id(SharedString::from(format!("home-instance-{name}")))
                    .role(Role::Button)
                    .aria_label(format!("{}: {}", t::aurora::view_details(), name))
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |style| style.border_color(ink))
                    .flex()
                    .min_w_0()
                    .items_center()
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .gap(SPACE_3)
                    .p(SPACE_3)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(crate::ui::instance_icon(entry, ICON_SIDEBAR, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name.clone()))
                            .child(div().truncate().text_sm().text_color(muted).child(detail)),
                    )

                    // The tile opens its instance.
                    .child(div().flex_none().text_color(cx.theme().foreground).child(PandoraIcon::ChevronRight))
                    .on_click(move |_, window, cx| {
                        root::switch_page(PageType::InstancePage { name: name.clone() }, &[PageType::Instances], window, cx);
                    })
                    .into_any_element()
            })
            .collect();

        if tiles.len() < INSTANCE_TILES {
            let data = self.data.clone();
            tiles.push(
                h_flex()
                    .id("home-add-instance")
                    .role(Role::Button)
                    .aria_label(t::instance::create())
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |style| style.bg(hover))
                    .rounded(CARD_RADIUS)
                    .border_1()
                    .justify_center()
                    .gap(SPACE_2)
                    .p(SPACE_2)
                    .cursor_pointer()
                    .text_sm()
                    .text_color(cx.theme().link)
                    .hover(move |style| style.bg(hover))
                    .border_dashed()
                    .border_color(cx.theme().link.opacity(0.70))
                    .child(PandoraIcon::Plus)
                    .child(t::instance::create())
                    .on_click(move |_, window, cx| {
                        crate::modals::create_instance::open_create_instance(
                            data.metadata.clone(), data.instances.clone(), data.backend_handle.clone(), window, cx,
                        );
                    })
                    .into_any_element(),
            );
        }
        let columns = if tiles.len() == 4 { 2 } else { tiles.len().min(3) as u16 };
        let all = div()
            .id("home-all-instances")
            .text_sm()
            .text_color(components::link_color(cx))
            .cursor_pointer()
            .hover(|style| style.underline())
            .child(t::aurora::show_all_instances())
            .on_click(|_, window, cx| root::switch_page(PageType::Instances, &[], window, cx));
        v_flex()
            .pt(SPACE_2)
            .flex_none()
            .gap(SPACE_3)
            .child(
                h_flex()
                    .gap(SPACE_2)
                    .flex_wrap()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap(SPACE_2)
                            .items_baseline()
                            .child(components::card_title(heading, cx))
                            .child(div().text_sm().text_color(muted).child("\u{b7}"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(t::aurora::instance_count(&instances.len().to_string())),
                            ),
                    )
                    .when(instances.len() > INSTANCE_TILES, |heading| heading.child(all)),
            )
            .child(div().grid().grid_cols(columns).gap(SPACE_3).children(tiles))
    }

    fn invalidate_quick_play(&mut self, cx: &mut Context<Self>) {
        self.quick_play_rows = None;
        cx.notify();
    }

    /// Recent worlds or servers from every instance, each launching the instance it belongs to.
    fn quick_play(&mut self, instances: &[InstanceEntry], window: &mut Window, cx: &mut Context<Self>) -> Div {
        let showing_servers = self.showing_servers;
        let opacity = crate::aurora_ui::motion::reveal(&showing_servers, window, cx);
        let entity = cx.entity();
        let tabs = quick_play::list_tabs(
            showing_servers,
            move |servers, _, cx| {
                entity.update(cx, |this, cx| {
                    if this.showing_servers != servers {
                        this.showing_servers = servers;
                        InterfaceConfig::get_mut(cx).home_quick_play_showing_servers = servers;
                        this.invalidate_quick_play(cx);
                    }
                })
            },
            cx,
        );

        let favourites = &InterfaceConfig::get(cx).favourite_servers;
        let cached = match &self.quick_play_rows {
            Some(QuickPlayRows::Servers { favourites: cached, .. }) => Arc::ptr_eq(cached, favourites),
            Some(QuickPlayRows::Worlds { .. }) => true,
            None => false,
        };
        if !cached {
            self.quick_play_rows = Some(self.collect_quick_play(instances, cx));
        }
        let (rows, loading): (Vec<_>, _) = match self.quick_play_rows.as_ref().unwrap() {
            QuickPlayRows::Servers { rows, loading, .. } => (
                rows.iter()
                    .enumerate()
                    .map(|(index, (target, server))| {
                        quick_play::server_row(index, target, server, true, None, &self.data, cx)
                    })
                    .collect(),
                *loading,
            ),
            QuickPlayRows::Worlds { rows, loading } => (
                rows.iter()
                    .enumerate()
                    .map(|(index, (target, world))| {
                        quick_play::world_row(index, target, world, true, false, &self.data, cx)
                    })
                    .collect(),
                *loading,
            ),
        };
        let rows = if rows.is_empty() && loading { None } else { Some(rows) };

        components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_2)
            .child(
                h_flex()
                    .gap(SPACE_2)
                    .flex_wrap()
                    .child(components::card_title(t::aurora::quick_play(), cx))
                    .when(rows.as_ref().is_some_and(|rows| !rows.is_empty()), |header| {
                        header
                            .child(div().text_sm().text_color(cx.theme().muted_foreground).child("\u{b7}"))
                            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(t::aurora::recent()))
                    })
                    .child(div().flex_1())
                    .child(tabs),
            )
            .child(quick_play::row_list(rows, showing_servers, opacity, cx))
    }

    // Starting a load clears the observed flag. Re-arm it whenever new rows arrive, so
    // later ping completions reach Home even when the instance list itself is cached.
    fn collect_quick_play(&mut self, instances: &[InstanceEntry], cx: &App) -> QuickPlayRows {
        let target = |entry: &InstanceEntry| LaunchTarget {
            id: entry.id,
            name: entry.name.clone(),
        };
        let mut loading = false;
        if self.showing_servers {
            let config = InterfaceConfig::get(cx);
            let mut seen = FxHashSet::default();
            let mut preferred = Vec::new();
            let mut others = Vec::new();
            for entry in instances {
                entry.servers_state.set_observed();
                if entry.servers_state.should_load() {
                    let serial = &self.serials.entry(entry.id).or_default().1;
                    self.data.backend_handle.send_with_serial(MessageToBackend::RequestLoadServers { id: entry.id }, serial);
                }
                let Some(servers) = entry.servers.read(cx) else {
                    loading = true;
                    continue;
                };
                for server in servers.iter() {
                    let key = server.ip.trim().to_ascii_lowercase();
                    let favourite = config.favourite_servers.contains(&key);
                    if !seen.insert(key) {
                        continue;
                    }
                    let rows = if favourite { &mut preferred } else { &mut others };
                    if rows.len() < QUICK_PLAY_ROWS {
                        rows.push((target(entry), server.clone()));
                    }
                }
            }
            preferred.extend(others.into_iter().take(QUICK_PLAY_ROWS - preferred.len()));
            QuickPlayRows::Servers {
                rows: preferred,
                loading,
                favourites: config.favourite_servers.clone(),
            }
        } else {
            let mut rows = Vec::new();
            for entry in instances {
                entry.worlds_state.set_observed();
                if entry.worlds_state.should_load() {
                    let serial = &self.serials.entry(entry.id).or_default().0;
                    self.data.backend_handle.send_with_serial(MessageToBackend::RequestLoadWorlds { id: entry.id }, serial);
                }
                if let Some(worlds) = entry.worlds.read(cx) {
                    rows.extend(worlds.iter().map(|world| (target(entry), world.clone())));
                } else {
                    loading = true;
                }
            }
            rows.sort_by_key(|(_, world)| std::cmp::Reverse(world.last_played));
            rows.truncate(QUICK_PLAY_ROWS);
            QuickPlayRows::Worlds { rows, loading }
        }
    }

    /// Shown before the first instance exists: create one with Aurora Client, or import.
    fn welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.clone();
        let create = action_button("home-create", ActionKind::Primary, CONTROL_LG, cx)
            .child(PandoraIcon::Plus)
            .child(t::instance::create())
            .on_click(move |_, window, cx| {
                crate::modals::create_instance::open_create_instance(
                    data.metadata.clone(),
                    data.instances.clone(),
                    data.backend_handle.clone(),
                    window,
                    cx,
                );
            });
        let import = action_button("home-import", ActionKind::Neutral, CONTROL_LG, cx)
            .child(PandoraIcon::Download)
            .child(t::import::label())
            .on_click(|_, window, cx| root::switch_page(PageType::Import, &[], window, cx));

        let welcome = components::card(cx)
            .bg(cx.theme().background.opacity(0.92))
            .flex()
            .flex_none()
            .my_auto()
            .w(rems(29.0))
            .max_w_full()
            .flex_col()
            .items_center()
            .text_center()
            .gap(SPACE_3)
            .p(SPACE_6)
            .child(crate::ui::aurora_mark().size(ICON_FEATURE))
            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(t::aurora::welcome()))
            .child(div().text_color(cx.theme().muted_foreground).child(t::aurora::welcome_desc()))
            .child(h_flex().flex_wrap().justify_center().pt(SPACE_3).gap(SPACE_2).child(create).child(import));
        div().size_full().p(SPACE_3).child(
            v_flex()
                .relative()
                .size_full()
                .child(panorama())
                .child(v_flex().size_full().p(SPACE_4).items_center().child(welcome).overflow_y_scrollbar()),
        )
    }
}
