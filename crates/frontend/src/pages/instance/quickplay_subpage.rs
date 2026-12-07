use std::ffi::OsString;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, InstanceServerSummary, InstanceWorldSummary},
    message::{BridgeDataLoadState, MessageToBackend, QuickPlayLaunch},
    serial::AtomicOptionSerial,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Colorize, Disableable, IndexPath, Sizable, button::{Button, ButtonVariants}, h_flex, list::{List, ListDelegate, ListItem, ListState}, spinner::Spinner, v_flex
};

use crate::{
    aurora_ui::{components::{self, ActionKind, action_button}, tokens::*},
    entity::{DataEntities, instance::InstanceEntry}, icon::PandoraIcon, interface_config::InterfaceConfig, png_render_cache, root,
};

pub struct InstanceQuickplaySubpage {
    instance: Entity<InstanceEntry>,
    backend_handle: BackendHandle,
    worlds_state: BridgeDataLoadState,
    world_list: Entity<ListState<WorldsListDelegate>>,
    servers_state: BridgeDataLoadState,
    server_list: Entity<ListState<ServersListDelegate>>,
    worlds_serial: AtomicOptionSerial,
    servers_serial: AtomicOptionSerial,
    /// Which list the Quick play card shows.
    showing_servers: bool,
}

impl InstanceQuickplaySubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        data: &DataEntities,
        mut window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let instance_entity = instance.clone();
        let instance = instance.read(cx);
        let instance_id = instance.id;

        let worlds_state = instance.worlds_state.clone();
        let servers_state = instance.servers_state.clone();

        let worlds = instance.worlds.read(cx).clone().map(|l| l.to_vec());
        let worlds_list_delegate = WorldsListDelegate {
            id: instance_id,
            name: instance.name.clone(),
            data: data.clone(),
            loaded: worlds.is_some(),
            worlds: worlds.clone().unwrap_or_default(),
            searched: worlds.unwrap_or_default(),
        };

        let servers = instance.servers.read(cx).clone().map(|l| l.to_vec());
        let servers_list_delegate = ServersListDelegate {
            id: instance_id,
            name: instance.name.clone(),
            data: data.clone(),
            loaded: servers.is_some(),
            servers: servers.clone().unwrap_or_default(),
            searched: servers.unwrap_or_default(),
            search_query: String::new(),
        };

        let worlds = instance.worlds.clone();
        let servers = instance.servers.clone();

        let window2 = &mut window;
        let world_list = cx.new(move |cx| {
            cx.observe(&worlds, |list: &mut ListState<WorldsListDelegate>, worlds, cx| {
                let worlds = worlds.read(cx).clone().map(|l| l.to_vec());
                let delegate = list.delegate_mut();
                delegate.loaded = worlds.is_some();
                delegate.worlds = worlds.clone().unwrap_or_default();
                delegate.searched = worlds.unwrap_or_default();
                cx.notify();
            })
            .detach();

            ListState::new(worlds_list_delegate, window2, cx).selectable(false).searchable(true)
        });

        let server_list = cx.new(move |cx| {
            cx.observe(&servers, |list: &mut ListState<ServersListDelegate>, servers, cx| {
                let servers = servers.read(cx).clone().map(|l| l.to_vec());
                let delegate = list.delegate_mut();
                delegate.set_servers(servers);
                cx.notify();
            })
            .detach();

            ListState::new(servers_list_delegate, window, cx).selectable(false).searchable(true)
        });

        cx.observe(&instance_entity, |_, _, cx| {
            cx.notify();
        })
        .detach();

        Self {
            instance: instance_entity,
            backend_handle: data.backend_handle.clone(),
            worlds_state,
            world_list,
            servers_state,
            server_list,
            worlds_serial: AtomicOptionSerial::default(),
            servers_serial: AtomicOptionSerial::default(),
            showing_servers: false,
        }
    }
}

impl Render for InstanceQuickplaySubpage {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let theme = cx.theme();
        let instance = self.instance.read(cx);
        let playtime = instance.playtime;
        let instance_id = instance.id;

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

        let muted = theme.muted_foreground;
        let last_played: SharedString = match playtime.last_played_unix_ms {
            Some(unix_ms) => format_last_played(unix_ms),
            None => t::aurora::never_played().into(),
        };
        let sessions: SharedString = match playtime.session_count {
            1 => t::aurora::one_session().into(),
            count => t::aurora::sessions(&count.to_string()).into(),
        };
        let summary: SharedString = if playtime.current_session_secs > 0 {
            format!("{} \u{b7} {}", t::aurora::playing_now(), format_playtime(playtime.current_session_secs)).into()
        } else {
            format!("{sessions} \u{b7} {} {}", t::aurora::last_played().to_lowercase(), last_played.to_lowercase()).into()
        };
        let week_secs: u64 = playtime.last_7_days_secs.iter().sum();

        let playtime_card = components::card(cx)
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(SPACE_2)
            .child(h_flex()
                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(t::aurora::playtime()))
                .child(div().text_color(muted).child(PandoraIcon::Clock)))
            .child(div().text_2xl().font_weight(FontWeight::BOLD).child(format_playtime(playtime.total_secs)))
            .child(div().text_sm().text_color(muted).truncate().child(summary))
            .child(h_flex()
                .pt(SPACE_2)
                .text_sm()
                .text_color(muted)
                .child(div().flex_1().child(t::aurora::last_7_days()))
                .child(format_playtime(week_secs)))
            .child(playtime_chart(&playtime.last_7_days_secs, cx));

        let showing_servers = self.showing_servers;
        let list_tabs = components::tab_strip(cx)
            .child(components::tab("show-worlds", t::instance::worlds(), !showing_servers, cx)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.showing_servers = false;
                    cx.notify();
                })))
            .child(components::tab("show-servers", t::instance::servers(), showing_servers, cx)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.showing_servers = true;
                    cx.notify();
                })));
        let list = if showing_servers {
            List::new(&self.server_list).search_placeholder(t::common::search()).into_any_element()
        } else {
            List::new(&self.world_list).search_placeholder(t::common::search()).into_any_element()
        };

        let quick_play_card = components::card(cx)
            .flex()
            .flex_col()
            .flex_grow(1.6)
            .flex_basis(relative(0.0))
            .min_w_0()
            .h_full()
            .gap(SPACE_2)
            .child(h_flex()
                .gap(SPACE_2)
                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(t::aurora::quick_play()))
                .child(list_tabs))
            .child(components::well(cx).flex().flex_col().flex_1().min_h_0().child(list));

        h_flex()
            .size_full()
            .items_start()
            .gap(SPACE_3)
            .child(playtime_card)
            .child(quick_play_card)
    }
}

/// The last seven days as bars in a sunken chart, oldest on the left. A day without play has no bar, so an empty
/// day never looks like a short session.
fn playtime_chart(days: &[u64; 7], cx: &App) -> impl IntoElement {
    let busiest = days.iter().copied().max().unwrap_or(0).max(1);
    let today = chrono::Utc::now().date_naive();
    let bars = days.iter().enumerate().map(|(index, secs)| {
        let date = today - chrono::Duration::days((days.len() - 1 - index) as i64);
        let label: SharedString = format!("{} \u{b7} {}", date.format("%Y-%m-%d"), format_playtime(*secs)).into();
        let share = *secs as f32 / busiest as f32;
        div()
            .id(("playtime-day", index))
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .justify_end()
            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx))
            .when(*secs > 0, |this| this.child(components::accent_face(cx).w_full().h(relative(share.max(0.04)))))
    });
    components::well(cx).flex().flex_row().items_end().gap(SPACE_1).p(SPACE_1).h(CHART_HEIGHT).children(bars)
}

/// One Quick play row: icon, name over a detail line, then the row's actions, above a groove.
fn quick_row(icon: Img, title: SharedString, detail: AnyElement, actions: Vec<AnyElement>) -> Div {
    h_flex()
        .relative()
        .w_full()
        .gap(SPACE_2)
        .px(SPACE_2)
        .py(SPACE_2)
        .child(components::raised(icon.size(ICON_ROW).flex_none()))
        .child(v_flex()
            .flex_1()
            .min_w_0()
            .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(title))
            .child(detail))
        .children(actions)
        .child(components::groove().absolute().bottom_0().left_0())
}

/// The theme-color Play or Join button of a Quick play row.
fn quick_action(id: impl Into<ElementId>, label: &'static str, cx: &App) -> Stateful<Div> {
    action_button(id, ActionKind::Primary, CONTROL_SM, cx).text_sm().child(PandoraIcon::Play).child(label)
}

/// "Today", "Yesterday", "3 days ago" or the date, from a Unix time in milliseconds.
fn format_last_played(unix_ms: i64) -> SharedString {
    let Some(played) = chrono::DateTime::from_timestamp_millis(unix_ms) else {
        return t::aurora::never_played().into();
    };
    let days = (chrono::Utc::now().date_naive() - played.date_naive()).num_days();
    match days {
        ..=0 => t::aurora::today().into(),
        1 => t::aurora::yesterday().into(),
        2..=30 => t::aurora::days_ago(&days.to_string()).into(),
        _ => played.format("%Y-%m-%d").to_string().into(),
    }
}

fn format_playtime(total_secs: u64) -> SharedString {
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;

    if hours > 0 {
        format!("{hours}{} {minutes}{}", t::time::h(), t::time::m()).into()
    } else if minutes > 0 {
        format!("{minutes}{} {seconds}{}", t::time::m(), t::time::s()).into()
    } else {
        format!("{seconds}{}", t::time::s()).into()
    }
}

pub struct WorldsListDelegate {
    id: InstanceID,
    name: SharedString,
    data: DataEntities,
    loaded: bool,
    worlds: Vec<InstanceWorldSummary>,
    searched: Vec<InstanceWorldSummary>,
}

impl ListDelegate for WorldsListDelegate {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.searched.len()
    }

    fn loading(&self, _cx: &App) -> bool {
        !self.loaded
    }

    fn render_loading(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .h_1_2()
            .items_center()
            .justify_center()
            .child(Spinner::new().color(cx.theme().muted_foreground).with_size(px(36.0)))
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let summary = self.searched.get(ix.row)?;

        let icon = if let Some(png_icon) = summary.png_icon.as_ref() {
            png_render_cache::render(png_icon.clone(), cx)
        } else {
            gpui::img(ImageSource::Resource(Resource::Embedded("images/default_world.png".into())))
        };

        let id = self.id;
        let name = self.name.clone();
        let data = self.data.clone();
        let target = summary.level_path.file_name().unwrap().to_owned();
        let play = quick_action(("play-world", ix.row), t::aurora::play_world(), cx)
            .on_click(move |_, window, cx| {
                root::start_instance(
                    id,
                    name.clone(),
                    Some(QuickPlayLaunch::Singleplayer(target.clone())),
                    &data,
                    window,
                    cx,
                );
            });
        let detail = div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .truncate()
            .child(SharedString::from(summary.subtitle.clone()));
        let item = ListItem::new(ix).p_0().child(quick_row(
            icon,
            SharedString::from(summary.title.clone()),
            detail.into_any_element(),
            vec![play.into_any_element()],
        ));

        Some(item)
    }

    fn set_selected_index(&mut self, _ix: Option<IndexPath>, _window: &mut Window, _cx: &mut Context<ListState<Self>>) {
    }

    fn perform_search(&mut self, query: &str, _window: &mut Window, _cx: &mut Context<ListState<Self>>) -> Task<()> {
        self.searched = self.worlds.iter().filter(|w| w.title.contains(query)).cloned().collect();

        Task::ready(())
    }
}

pub struct ServersListDelegate {
    id: InstanceID,
    name: SharedString,
    data: DataEntities,
    loaded: bool,
    servers: Vec<InstanceServerSummary>,
    searched: Vec<InstanceServerSummary>,
    search_query: String,
}

impl ListDelegate for ServersListDelegate {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.searched.len()
    }

    fn loading(&self, _cx: &App) -> bool {
        !self.loaded
    }

    fn render_loading(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .h_1_2()
            .items_center()
            .justify_center()
            .child(Spinner::new().color(cx.theme().muted_foreground).with_size(px(36.0)))
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let interface_config = InterfaceConfig::get(cx);

        let hide_server_addresses = interface_config.hide_server_addresses;

        let summary = self.searched.get(ix.row)?;
        let can_reorder = self.can_reorder();

        let icon = if let Some(png_icon) = summary.png_icon.as_ref() {
            png_render_cache::render(png_icon.clone(), cx)
        } else {
            gpui::img(ImageSource::Resource(Resource::Embedded("images/default_world.png".into())))
        };

        // Address, players and ping on one line; the MOTD stays out of the compact row.
        let theme = cx.theme();
        let mut facts: Vec<AnyElement> = Vec::new();
        if !hide_server_addresses {
            facts.push(div().truncate().child(SharedString::from(summary.ip.to_string())).into_any_element());
        }
        if let Some(players) = summary.status.as_ref().and_then(|status| status.players.as_ref()) {
            facts.push(h_flex()
                .flex_none()
                .gap(SPACE_1)
                .child(div().size(SPACE_2).bg(theme.success))
                .child(t::aurora::online(&players.online.to_string()))
                .into_any_element());
        }
        if let Some(ping) = summary.ping.as_ref() {
            let millis = ping.as_millis();
            let color = if millis < 25 {
                theme.success
            } else if millis < 175 {
                theme.warning.mix_oklab(theme.success, (millis-25) as f32 / 150.0)
            } else if millis < 575 {
                theme.danger.mix_oklab(theme.warning, (millis-175) as f32 / 400.0)
            } else {
                theme.danger
            };
            facts.push(div().flex_none().text_color(color).child(format!("{millis} ms")).into_any_element());
        }
        if summary.status.is_none() {
            facts.push(if summary.pinging {
                div().flex_none().child(t::instance::quickplay::pinging()).into_any_element()
            } else {
                div().flex_none().text_color(theme.danger).child(t::instance::quickplay::unable_to_get_status()).into_any_element()
            });
        }
        let mut detail = h_flex().min_w_0().gap(SPACE_1).text_sm().text_color(theme.muted_foreground);
        for (index, fact) in facts.into_iter().enumerate() {
            if index > 0 {
                detail = detail.child(div().flex_none().child("\u{b7}"));
            }
            detail = detail.child(fact);
        }

        let id = self.id;
        let name = self.name.clone();
        let data = self.data.clone();
        let target = OsString::from(summary.ip.to_string());
        let row_index = ix.row;

        let move_up = Button::new(("server-up", row_index))
            .ghost()
            .compact()
            .small()
            .icon(PandoraIcon::ArrowUp)
            .disabled(!can_reorder || row_index == 0)
            .on_click(cx.listener(move |this, _, _, cx| {
                let delegate = this.delegate_mut();
                if !delegate.can_reorder() || row_index == 0 {
                    return;
                }
                delegate.reorder_servers(row_index, row_index.saturating_sub(1), cx);
            }));

        let move_down = Button::new(("server-down", row_index))
            .ghost()
            .compact()
            .small()
            .icon(PandoraIcon::ArrowDown)
            .disabled(!can_reorder || row_index + 1 >= self.searched.len())
            .on_click(cx.listener(move |this, _, _, cx| {
                let delegate = this.delegate_mut();
                if !delegate.can_reorder() || row_index + 1 >= delegate.searched.len() {
                    return;
                }
                delegate.reorder_servers(row_index, row_index + 1, cx);
            }));

        let join = quick_action(("join-server", row_index), t::aurora::join(), cx)
            .on_click(move |_, window, cx| {
                root::start_instance(
                    id,
                    name.clone(),
                    Some(QuickPlayLaunch::Multiplayer(target.clone())),
                    &data,
                    window,
                    cx,
                );
            });

        let item = ListItem::new(ix).p_0().child(quick_row(
            icon,
            SharedString::from(summary.name.clone()),
            detail.into_any_element(),
            vec![move_up.into_any_element(), move_down.into_any_element(), join.into_any_element()],
        ));

        Some(item)
    }

    fn set_selected_index(&mut self, _ix: Option<IndexPath>, _window: &mut Window, _cx: &mut Context<ListState<Self>>) {
    }

    fn perform_search(&mut self, query: &str, _window: &mut Window, _cx: &mut Context<ListState<Self>>) -> Task<()> {
        self.search_query = query.to_string();
        self.searched = self.apply_search(query);

        Task::ready(())
    }
}

impl ServersListDelegate {
    fn can_reorder(&self) -> bool {
        self.search_query.is_empty()
    }

    fn set_servers(&mut self, servers: Option<Vec<InstanceServerSummary>>) {
        self.loaded = servers.is_some();
        self.servers = servers.unwrap_or_default();
        self.searched = self.apply_search(&self.search_query);
    }

    fn apply_search(&self, query: &str) -> Vec<InstanceServerSummary> {
        if query.is_empty() {
            self.servers.clone()
        } else {
            self.servers.iter().filter(|w| w.name.contains(query)).cloned().collect()
        }
    }

    fn reorder_servers(&mut self, from_index: usize, to_index: usize, cx: &mut Context<ListState<Self>>) {
        if !self.can_reorder() {
            return;
        }

        self.data.backend_handle.send(MessageToBackend::ReorderServers {
            id: self.id,
            from_index,
            to_index,
        });
        cx.notify();
    }
}
