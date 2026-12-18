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
    scroll::ScrollableElement,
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

fn server_matches(name: &str, address: &str, query: &str, hide_address: bool) -> bool {
    query.is_empty() || name.to_lowercase().contains(query) || (!hide_address && address.to_lowercase().contains(query))
}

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
            .filter(|(_, server)| server_matches(&server.name, &server.ip, query, config.hide_server_addresses))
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

    fn list_tabs(&self, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity();
        quick_play::list_tabs(
            self.showing_servers,
            move |servers, _, cx| {
                entity.update(cx, |this, cx| {
                    this.showing_servers = servers;
                    InterfaceConfig::get_mut(cx).instance_quick_play_showing_servers = servers;
                    cx.notify();
                })
            },
            cx,
        )
    }

    fn overview(&self, window: &mut Window, opacity: f32, cx: &mut Context<Self>) -> AnyElement {
        let playtime = self.instance.read(cx).playtime;
        let showing_servers = self.showing_servers;
        let tabs = self.list_tabs(cx);
        let rows = if showing_servers {
            self.server_rows("", OVERVIEW_ROWS, false, false, cx)
        } else {
            self.world_rows("", OVERVIEW_ROWS, false, cx)
        };
        let show_all = div()
            .id("quick-play-show-all")
            .text_sm()
            .text_color(components::link_color(cx))
            .cursor_pointer()
            .hover(|style| style.underline())
            .child(t::aurora::show_all())
            .on_click(|_, _, cx| InterfaceConfig::get_mut(cx).instance_subpage = InstanceSubpageType::Worlds);

        let quick_play_card = components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_2)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(SPACE_2)
                    .child(components::card_title(t::aurora::quick_play(), cx))
                    .child(div().flex_1())
                    .child(tabs)
                    .child(show_all),
            )
            .child(quick_play::row_list(rows, showing_servers, opacity, cx));

        v_flex()
            .size_full()
            .child(quick_play::dashboard(&playtime, None, quick_play_card, window, cx))
            .overflow_y_scrollbar()
            .into_any_element()
    }

    fn library_card(&self, servers: bool, compact: bool, cx: &mut Context<Self>) -> Div {
        let (id, title, search) = if servers {
            ("server-rows", t::instance::servers(), &self.server_search)
        } else {
            ("world-rows", t::instance::worlds(), &self.world_search)
        };
        let query = Self::query(search, cx);
        let rows = if servers {
            self.server_rows(&query, usize::MAX, true, self.favourites_only, cx)
        } else {
            self.world_rows(&query, usize::MAX, true, cx)
        };
        let count = rows.as_ref().map(Vec::len);
        let filtered = !query.is_empty() || (servers && self.favourites_only);
        let body = if count == Some(0) && filtered {
            self.no_matches(servers, query.is_empty(), cx).into_any_element()
        } else {
            quick_play::row_list(rows, servers, 1.0, cx)
        };

        let heading = if compact {
            self.list_tabs(cx)
        } else {
            components::card_title(title, cx)
        };
        let header = h_flex()
            .gap(SPACE_2)
            .flex_wrap()
            .child(heading)
            .when_some(count, |row, count| {
                row.child(div().text_xs().text_color(cx.theme().muted_foreground).child(count.to_string()))
            })
            .when(servers, |row| {
                let favourites = Button::new("servers-favourites-filter")
                    .small()
                    .compact()
                    .icon(if self.favourites_only {
                        PandoraIcon::StarFilled
                    } else {
                        PandoraIcon::Star
                    })
                    .label(t::aurora::servers_favourites_only())
                    .when(self.favourites_only, |button| button.primary())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.favourites_only = !this.favourites_only;
                        InterfaceConfig::get_mut(cx).instance_quick_play_favourites_only = this.favourites_only;
                        cx.notify();
                    }));
                row.child(div().flex_1()).child(favourites)
            });

        components::card(cx)
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .max_h_full()
            .gap(SPACE_2)
            .child(header)
            .child(Input::new(search).rounded_full().prefix(PandoraIcon::Search).cleanable(true).small())
            .child(v_flex().flex_1().min_h_0().pr(SCROLLBAR_GUTTER).child(body).overflow_y_scrollbar().id(id))
    }

    fn no_matches(&self, servers: bool, query_empty: bool, cx: &mut Context<Self>) -> Div {
        let (title, label) = if !servers {
            (t::aurora::no_matching_worlds(), t::aurora::clear_search())
        } else if query_empty {
            (t::aurora::no_favourite_servers(), t::aurora::clear_filters())
        } else {
            (t::aurora::no_matching_servers(), t::aurora::clear_filters())
        };
        let reset = Button::new(if servers {
            "clear-server-filters"
        } else {
            "clear-world-search"
        })
        .label(label)
        .on_click(cx.listener(move |this, _, window, cx| {
            let search = if servers {
                &this.server_search
            } else {
                &this.world_search
            };
            search.update(cx, |state, cx| state.set_value("", window, cx));
            if servers && this.favourites_only {
                this.favourites_only = false;
                InterfaceConfig::get_mut(cx).instance_quick_play_favourites_only = false;
            }
            cx.notify();
        }));
        components::filter_empty(title, reset, cx)
    }

}

impl Render for InstanceQuickplaySubpage {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let instance_id = self.instance.read(cx).id;
        let split = self.layout == QuickplayLayout::Worlds
            && window.viewport_size().width >= window.rem_size() * WORLD_LISTS_WINDOW.0;

        if split || !self.showing_servers {
            self.worlds_state.set_observed();
            if self.worlds_state.should_load() {
                self.backend_handle
                    .send_with_serial(MessageToBackend::RequestLoadWorlds { id: instance_id }, &self.worlds_serial);
            }
        }
        if split || self.showing_servers {
            self.servers_state.set_observed();
            if self.servers_state.should_load() {
                self.backend_handle
                    .send_with_serial(MessageToBackend::RequestLoadServers { id: instance_id }, &self.servers_serial);
            }
        }

        let opacity = crate::aurora_ui::motion::reveal(&self.showing_servers, window, cx);
        match self.layout {
            QuickplayLayout::Overview => self.overview(window, opacity, cx),
            QuickplayLayout::Worlds => h_flex()
                .opacity(opacity)
                .size_full()
                .items_stretch()
                .gap(SPACE_3)
                .when(split || !self.showing_servers, |row| row.child(self.library_card(false, !split, cx)))
                .when(split || self.showing_servers, |row| row.child(self.library_card(true, !split, cx)))
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::server_matches;

    #[test]
    fn server_search_respects_address_privacy() {
        let matches = |query, hidden| server_matches("Winter Build", "Play.Example.org:25565", query, hidden);
        assert!(matches("winter", true));
        assert!(matches("example.org", false));
        assert!(!matches("example.org", true));
        assert!(!matches("25565", true));
        assert!(matches("", true));
    }
}
