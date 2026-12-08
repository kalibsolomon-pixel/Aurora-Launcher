use bridge::{
    handle::BackendHandle,
    instance::{InstanceServerSummary, InstanceWorldSummary},
    message::{BridgeDataLoadState, MessageToBackend},
    serial::AtomicOptionSerial,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};

use crate::{
    aurora_ui::{components, tokens::*},
    component::quick_play::{self, LaunchTarget, ServerReorder},
    entity::{DataEntities, instance::InstanceEntry},
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    pages::instance::instance_page::InstanceSubpageType,
};

/// Rows the Overview's Quick play card shows before "Show all" leads to the Worlds tab.
const OVERVIEW_ROWS: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QuickplayLayout {
    /// Playtime beside a short Quick play card of recent worlds or servers.
    Overview,
    /// Every world and every server, each in its own card with a search field.
    Worlds,
}

pub struct InstanceQuickplaySubpage {
    instance: Entity<InstanceEntry>,
    data: DataEntities,
    backend_handle: BackendHandle,
    layout: QuickplayLayout,
    worlds_state: BridgeDataLoadState,
    servers_state: BridgeDataLoadState,
    worlds_serial: AtomicOptionSerial,
    servers_serial: AtomicOptionSerial,
    world_search: Entity<InputState>,
    server_search: Entity<InputState>,
    /// Which list the Overview's Quick play card shows.
    showing_servers: bool,
    /// Filters the Worlds tab's server list to pinned favourites only.
    favourites_only: bool,
    _subscriptions: Vec<Subscription>,
}

impl InstanceQuickplaySubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        data: &DataEntities,
        layout: QuickplayLayout,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let entry = instance.read(cx);
        let worlds_state = entry.worlds_state.clone();
        let servers_state = entry.servers_state.clone();
        let worlds = entry.worlds.clone();
        let servers = entry.servers.clone();

        let world_search = cx.new(|cx| InputState::new(window, cx).placeholder(t::aurora::search_worlds()).clean_on_escape());
        let server_search = cx.new(|cx| InputState::new(window, cx).placeholder(t::aurora::search_servers()).clean_on_escape());
        let on_search = |_: &mut Self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>| {
            if let InputEvent::Change = event {
                cx.notify();
            }
        };
        let _subscriptions = vec![
            cx.observe(instance, |_, _, cx| cx.notify()),
            cx.observe(&worlds, |_, _, cx| cx.notify()),
            cx.observe(&servers, |_, _, cx| cx.notify()),
            cx.subscribe(&world_search, on_search),
            cx.subscribe(&server_search, on_search),
        ];

        Self {
            instance: instance.clone(),
            data: data.clone(),
            backend_handle: data.backend_handle.clone(),
            layout,
            worlds_state,
            servers_state,
            worlds_serial: AtomicOptionSerial::default(),
            servers_serial: AtomicOptionSerial::default(),
            world_search,
            server_search,
            showing_servers: InterfaceConfig::get(cx).instance_quick_play_showing_servers,
            favourites_only: InterfaceConfig::get(cx).instance_quick_play_favourites_only,
            _subscriptions,
        }
    }

    fn target(&self, cx: &App) -> LaunchTarget {
        let entry = self.instance.read(cx);
        LaunchTarget {
            id: entry.id,
            name: entry.name.clone(),
        }
    }

    fn query(search: &Entity<InputState>, cx: &App) -> String {
        search.read(cx).value().trim().to_lowercase()
    }

    /// World rows, most recently played first, filtered by `query` and cut to `limit`.
    fn world_rows(&self, query: &str, limit: usize, show_backups: bool, cx: &mut App) -> Option<Vec<AnyElement>> {
        let target = self.target(cx);
        let mut worlds: Vec<InstanceWorldSummary> = self.instance.read(cx).worlds.read(cx).as_ref()?.to_vec();
        worlds.sort_by(|a, b| b.last_played.cmp(&a.last_played));
        let mut rows = Vec::new();
        for world in worlds
            .iter()
            .filter(|world| query.is_empty() || world.title.to_lowercase().contains(query))
            .take(limit)
        {
            rows.push(quick_play::world_row(rows.len(), &target, world, false, show_backups, &self.data, cx));
        }
        Some(rows)
    }

    /// Server rows with favourite servers floated to the top. Reordering is offered while the full list matches
    /// `servers.dat` order.
    fn server_rows(
        &self,
        query: &str,
        limit: usize,
        reorderable: bool,
        favourites_only: bool,
        cx: &mut App,
    ) -> Option<Vec<AnyElement>> {
        let target = self.target(cx);
        let servers: Vec<InstanceServerSummary> = self.instance.read(cx).servers.read(cx).as_ref()?.to_vec();
        let count = servers.len();
        let config = InterfaceConfig::get(cx);
        let mut indexed: Vec<(usize, &InstanceServerSummary, bool)> = servers
            .iter()
            .enumerate()
            .filter(|(_, server)| query.is_empty() || server.name.to_lowercase().contains(query))
            .map(|(idx, server)| (idx, server, config.is_favourite_server(&server.ip)))
            .filter(|(_, _, is_fav)| !favourites_only || *is_fav)
            .collect();
        indexed.sort_by_key(|(_, _, is_fav)| !*is_fav);

        let visual_order_matches_raw = query.is_empty()
            && !favourites_only
            && limit >= count
            && indexed.iter().enumerate().all(|(pos, (raw_idx, _, _))| pos == *raw_idx);

        let mut rows = Vec::new();
        for (raw_index, server, _) in indexed.into_iter().take(limit) {
            let reorder = reorderable.then(|| ServerReorder {
                index: raw_index,
                count,
                enabled: visual_order_matches_raw,
                backend_handle: self.backend_handle.clone(),
            });
            rows.push(quick_play::server_row(raw_index, &target, server, false, reorder, &self.data, cx));
        }
        Some(rows)
    }

    fn overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let playtime = self.instance.read(cx).playtime;
        let showing_servers = self.showing_servers;
        let entity = cx.entity();
        let tabs = quick_play::list_tabs(
            showing_servers,
            move |servers, _, cx| {
                entity.update(cx, |this, cx| {
                    this.showing_servers = servers;
                    InterfaceConfig::get_mut(cx).instance_quick_play_showing_servers = servers;
                    cx.notify();
                })
            },
            cx,
        );
        let rows = if showing_servers {
            self.server_rows("", OVERVIEW_ROWS, false, false, cx)
        } else {
            self.world_rows("", OVERVIEW_ROWS, false, cx)
        };
        let show_all = div()
            .id("quick-play-show-all")
            .text_sm()
            .text_color(crate::aurora_ui::theme::lifted(crate::aurora_ui::theme::lifted(cx.theme().primary)))
            .cursor_pointer()
            .hover(|style| style.underline())
            .child(t::aurora::show_all())
            .on_click(|_, _, cx| InterfaceConfig::get_mut(cx).instance_subpage = InstanceSubpageType::Worlds);

        let quick_play_card = components::card(cx)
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
                    .child(div().flex_1())
                    .child(tabs)
                    .child(show_all),
            )
            .child(
                v_flex()
                    .flex_shrink(1.0)
                    .min_h_0()
                    .child(quick_play::row_list(rows, "quick-play-rows", cx)),
            );

        // Both cards are as tall as the taller one, and the row shrinks to fit the page.
        h_flex()
            .w_full()
            .max_h_full()
            .min_h_0()
            .items_stretch()
            .gap(SPACE_3)
            .child(quick_play::playtime_card(&playtime, None, cx).flex_1().min_w_0())
            .child(quick_play_card)
            .into_any_element()
    }

    fn worlds(&self, cx: &mut Context<Self>) -> AnyElement {
        let list_card = |header: AnyElement, search: &Entity<InputState>, rows: AnyElement, cx: &App| {
            components::card(cx)
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .max_h_full()
                .gap(SPACE_2)
                .child(header)
                .child(Input::new(search).prefix(PandoraIcon::Search).small())
                .child(v_flex().flex_shrink(1.0).min_h_0().child(rows))
        };
        let world_query = Self::query(&self.world_search, cx);
        let server_query = Self::query(&self.server_search, cx);
        let world_rows = self.world_rows(&world_query, usize::MAX, true, cx);
        let server_rows = self.server_rows(&server_query, usize::MAX, true, self.favourites_only, cx);
        let world_count = world_rows.as_ref().map(Vec::len);
        let server_count = server_rows.as_ref().map(Vec::len);
        let worlds = quick_play::row_list(world_rows, "world-rows", cx);
        let servers = quick_play::row_list(server_rows, "server-rows", cx);

        let muted = cx.theme().muted_foreground;
        let worlds_header = h_flex()
            .gap(SPACE_2)
            .items_baseline()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(t::instance::worlds()))
            .when_some(world_count, |row, count| {
                row.child(div().text_xs().text_color(muted).child(count.to_string()))
            })
            .into_any_element();
        let fav_toggle = {
            let mut btn = Button::new("servers-favourites-filter")
                .small()
                .compact()
                .icon(if self.favourites_only { PandoraIcon::StarFilled } else { PandoraIcon::Star })
                .label(t::aurora::servers_favourites_only())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.favourites_only = !this.favourites_only;
                    InterfaceConfig::get_mut(cx).instance_quick_play_favourites_only = this.favourites_only;
                    cx.notify();
                }));
            if self.favourites_only {
                btn = btn.primary();
            }
            btn
        };
        let servers_header = h_flex()
            .gap(SPACE_2)
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .gap(SPACE_2)
                    .items_baseline()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t::instance::servers()))
                    .when_some(server_count, |row, count| {
                        row.child(div().text_xs().text_color(muted).child(count.to_string()))
                    }),
            )
            .child(fav_toggle)
            .into_any_element();

        h_flex()
            .size_full()
            .items_stretch()
            .gap(SPACE_3)
            .child(list_card(worlds_header, &self.world_search, worlds, cx))
            .child(list_card(servers_header, &self.server_search, servers, cx))
            .into_any_element()
    }
}

impl Render for InstanceQuickplaySubpage {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let instance_id = self.instance.read(cx).id;

        self.worlds_state.set_observed();
        if self.worlds_state.should_load() {
            self.backend_handle
                .send_with_serial(MessageToBackend::RequestLoadWorlds { id: instance_id }, &self.worlds_serial);
        }

        self.servers_state.set_observed();
        if self.servers_state.should_load() {
            self.backend_handle
                .send_with_serial(MessageToBackend::RequestLoadServers { id: instance_id }, &self.servers_serial);
        }

        match self.layout {
            QuickplayLayout::Overview => self.overview(cx),
            QuickplayLayout::Worlds => self.worlds(cx),
        }
    }
}
