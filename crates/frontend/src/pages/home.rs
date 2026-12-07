//! Home: the launcher's dashboard, after Aurora 2.x's Home in the C2 style. A hero card plays the Home instance and
//! switches it; below, playtime across every instance and Quick play for recent worlds and servers from all of
//! them. It replaces Pandora's Quickplay page; an instance's own page keeps its tabs.

use bridge::{
    instance::{InstanceID, InstanceServerSummary, InstanceWorldSummary},
    message::MessageToBackend,
    serial::AtomicOptionSerial,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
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
        instance::{InstanceEntries, InstanceEntry},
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

pub struct HomePage {
    data: DataEntities,
    /// Which list the Quick play card shows.
    showing_servers: bool,
    /// Load requests for each instance's worlds and servers, so Quick play can list them.
    serials: FxHashMap<InstanceID, (AtomicOptionSerial, AtomicOptionSerial)>,
    /// Re-render when an instance, its worlds or its servers change.
    observers: FxHashMap<InstanceID, [Subscription; 3]>,
    _instances_subscription: Subscription,
}

impl HomePage {
    pub fn new(data: &DataEntities, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _instances_subscription = cx.observe(&data.instances, |_, _, cx| cx.notify());
        Self {
            data: data.clone(),
            showing_servers: false,
            serials: FxHashMap::default(),
            observers: FxHashMap::default(),
            _instances_subscription,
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entities: Vec<Entity<InstanceEntry>> = self
            .data
            .instances
            .read(cx)
            .entries
            .values()
            .filter(|entry| entry.read(cx).name != schema::quickplay::INSTANCE_NAME)
            .cloned()
            .collect();
        let Some(home_id) = home_instance(&self.data, cx) else {
            return self.welcome(cx).into_any_element();
        };
        self.watch(&entities, cx);

        // Most recently played first, so Quick play and the switcher lead with what was played last.
        let mut instances: Vec<InstanceEntry> = entities.iter().map(|entry| entry.read(cx).clone()).collect();
        instances.sort_by_key(|entry| std::cmp::Reverse(entry.playtime.last_played_unix_ms.unwrap_or(i64::MIN)));
        let Some(home) = instances.iter().find(|entry| entry.id == home_id).cloned() else {
            return self.welcome(cx).into_any_element();
        };

        let playtime = quick_play::combined_playtime(instances.iter().map(|entry| &entry.playtime));
        v_flex()
            .size_full()
            .p(SPACE_3)
            .gap(SPACE_3)
            .child(self.hero(&home, &instances, cx))
            // Both cards are as tall as the taller one, as in the mockup, and the row shrinks to fit the page.
            .child(
                h_flex()
                    .flex_shrink(1.0)
                    .min_h_0()
                    .items_stretch()
                    .gap(SPACE_3)
                    .child(
                        quick_play::playtime_card(&playtime, Some(t::aurora::all_instances().into()), cx)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(self.quick_play(&instances, cx)),
            )
            .into_any_element()
    }
}

impl HomePage {
    /// Observes every instance and asks for its worlds and servers, dropping instances that went away.
    fn watch(&mut self, entities: &[Entity<InstanceEntry>], cx: &mut Context<Self>) {
        let live: FxHashSet<InstanceID> = entities.iter().map(|entry| entry.read(cx).id).collect();
        self.observers.retain(|id, _| live.contains(id));
        self.serials.retain(|id, _| live.contains(id));

        for entity in entities {
            let entry = entity.read(cx);
            let id = entry.id;
            let (worlds, servers) = (entry.worlds.clone(), entry.servers.clone());
            let (worlds_state, servers_state) = (entry.worlds_state.clone(), entry.servers_state.clone());
            if !self.observers.contains_key(&id) {
                let observers = [
                    cx.observe(entity, |_, _, cx| cx.notify()),
                    cx.observe(&worlds, |_, _, cx| cx.notify()),
                    cx.observe(&servers, |_, _, cx| cx.notify()),
                ];
                self.observers.insert(id, observers);
            }

            let (worlds_serial, servers_serial) = self.serials.entry(id).or_default();
            worlds_state.set_observed();
            if worlds_state.should_load() {
                self.data
                    .backend_handle
                    .send_with_serial(MessageToBackend::RequestLoadWorlds { id }, worlds_serial);
            }
            servers_state.set_observed();
            if servers_state.should_load() {
                self.data
                    .backend_handle
                    .send_with_serial(MessageToBackend::RequestLoadServers { id }, servers_serial);
            }
        }
    }

    /// The hero: the Home instance's art, name and chips, its Play button, and a switcher for the Home instance.
    fn hero(&self, home: &InstanceEntry, instances: &[InstanceEntry], cx: &mut Context<Self>) -> impl IntoElement {
        let name = home.name.clone();
        let open = div()
            .id("home-open-instance")
            .cursor_pointer()
            .hover(|style| style.underline())
            .text_2xl()
            .font_weight(FontWeight::BOLD)
            .truncate()
            .child(name.clone())
            .on_click(move |_, window, cx| {
                root::switch_page(PageType::InstancePage { name: name.clone() }, &[PageType::Instances], window, cx);
            });

        let choices: Vec<(SharedString, bool)> =
            instances.iter().map(|entry| (entry.name.clone(), entry.id == home.id)).collect();
        let switcher = Button::new("home-switch-instance")
            .primary()
            .icon(PandoraIcon::ChevronDown)
            .w(CONTROL_LG)
            .h(CONTROL_LG)
            .tooltip(t::aurora::switch_instance())
            // Anchored at its right edge, so the menu opens inward from the window edge.
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for (name, selected) in &choices {
                    let name = name.clone();
                    menu = menu.item(PopupMenuItem::new(name.clone()).checked(*selected).on_click(move |_, _, cx| {
                        InterfaceConfig::get_mut(cx).home_instance = Some(name.clone());
                    }));
                }
                menu
            });

        components::card(cx)
            .flex()
            .flex_row()
            .items_center()
            .gap(SPACE_4)
            .p(SPACE_4)
            .child(crate::ui::instance_icon(home, ICON_FEATURE, cx))
            .child(v_flex().flex_1().min_w_0().gap(SPACE_2).child(open).child(instance_chips(home, cx)))
            .child(h_flex().child(status_actions(home, &self.data, cx)).child(switcher))
    }

    /// Recent worlds or servers from every instance, each launching the instance it belongs to.
    fn quick_play(&self, instances: &[InstanceEntry], cx: &mut Context<Self>) -> impl IntoElement {
        let showing_servers = self.showing_servers;
        let entity = cx.entity();
        let tabs = quick_play::list_tabs(
            showing_servers,
            move |servers, _, cx| {
                entity.update(cx, |this, cx| {
                    this.showing_servers = servers;
                    cx.notify();
                })
            },
            cx,
        );

        let target = |entry: &InstanceEntry| LaunchTarget {
            id: entry.id,
            name: entry.name.clone(),
        };
        let mut rows = Vec::new();
        let mut loading = false;
        if showing_servers {
            // Servers in each instance's order, instances by recent play; an address listed twice shows once,
            // with favourite servers pinned to the top.
            let mut seen = FxHashSet::default();
            let mut servers: Vec<(LaunchTarget, InstanceServerSummary)> = Vec::new();
            for entry in instances {
                match entry.servers.read(cx).as_ref() {
                    Some(list) => servers.extend(
                        list.iter()
                            .filter(|server| seen.insert(server.ip.to_lowercase()))
                            .map(|server| (target(entry), server.clone())),
                    ),
                    None => loading = true,
                }
            }
            let config = InterfaceConfig::get(cx);
            servers.sort_by_key(|(_, server)| !config.is_favourite_server(&server.ip));
            for (index, (target, server)) in servers.iter().take(QUICK_PLAY_ROWS).enumerate() {
                rows.push(quick_play::server_row(index, target, server, true, None, &self.data, cx));
            }
        } else {
            let mut worlds: Vec<(LaunchTarget, InstanceWorldSummary)> = Vec::new();
            for entry in instances {
                match entry.worlds.read(cx).as_ref() {
                    Some(list) => worlds.extend(list.iter().map(|world| (target(entry), world.clone()))),
                    None => loading = true,
                }
            }
            worlds.sort_by(|(_, a), (_, b)| b.last_played.cmp(&a.last_played));
            for (index, (target, world)) in worlds.iter().take(QUICK_PLAY_ROWS).enumerate() {
                rows.push(quick_play::world_row(index, target, world, true, false, &self.data, cx));
            }
        }
        let rows = if rows.is_empty() && loading { None } else { Some(rows) };

        components::card(cx)
            .flex()
            .flex_col()
            .flex_grow(1.6)
            .flex_basis(relative(0.0))
            .min_w_0()
            .max_h_full()
            .gap(SPACE_2)
            .child(
                h_flex()
                    .gap(SPACE_2)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t::aurora::quick_play()))
                    .child(div().text_sm().text_color(cx.theme().muted_foreground).child(t::aurora::recent()))
                    .child(div().flex_1())
                    .child(tabs),
            )
            .child(
                v_flex()
                    .flex_shrink(1.0)
                    .min_h_0()
                    .child(quick_play::row_list(rows, "home-quick-play", cx)),
            )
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

        v_flex().size_full().p(SPACE_3).items_center().justify_center().child(
            components::card(cx)
                .flex()
                .flex_col()
                .items_center()
                .gap(SPACE_3)
                .p(SPACE_6)
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(t::aurora::welcome()))
                .child(div().text_color(cx.theme().muted_foreground).child(t::aurora::welcome_desc()))
                .child(h_flex().pt(SPACE_3).gap(SPACE_2).child(create).child(import)),
        )
    }
}
