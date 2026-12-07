use std::ffi::OsString;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, InstanceServerSummary, InstanceWorldSummary},
    message::{BridgeDataLoadState, MessageToBackend, QuickPlayLaunch},
    serial::AtomicOptionSerial,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Colorize, Disableable, Sizable, button::{Button, ButtonVariants}, h_flex,
    input::{Input, InputEvent, InputState}, scroll::ScrollableElement, spinner::Spinner, v_flex,
};

use crate::{
    aurora_ui::{bevel, components::{self, ActionKind, action_button}, tokens::*},
    entity::{DataEntities, instance::InstanceEntry}, icon::PandoraIcon, interface_config::InterfaceConfig, png_render_cache, root,
};

pub struct InstanceQuickplaySubpage {
    instance: Entity<InstanceEntry>,
    data: DataEntities,
    backend_handle: BackendHandle,
    worlds_state: BridgeDataLoadState,
    servers_state: BridgeDataLoadState,
    worlds_serial: AtomicOptionSerial,
    servers_serial: AtomicOptionSerial,
    search: Entity<InputState>,
    /// Which list the Quick play card shows.
    showing_servers: bool,
    _subscriptions: Vec<Subscription>,
}

impl InstanceQuickplaySubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        data: &DataEntities,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let entry = instance.read(cx);
        let worlds_state = entry.worlds_state.clone();
        let servers_state = entry.servers_state.clone();
        let worlds = entry.worlds.clone();
        let servers = entry.servers.clone();

        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t::common::search()).clean_on_escape());
        let _subscriptions = vec![
            cx.observe(instance, |_, _, cx| cx.notify()),
            cx.observe(&worlds, |_, _, cx| cx.notify()),
            cx.observe(&servers, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
        ];

        Self {
            instance: instance.clone(),
            data: data.clone(),
            backend_handle: data.backend_handle.clone(),
            worlds_state,
            servers_state,
            worlds_serial: AtomicOptionSerial::default(),
            servers_serial: AtomicOptionSerial::default(),
            search,
            showing_servers: false,
            _subscriptions,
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
        let rows = if showing_servers { self.server_rows(cx) } else { self.world_rows(cx) };

        // The card is as tall as its rows and scrolls only when they outgrow the page.
        let quick_play_card = components::card(cx)
            .flex()
            .flex_col()
            .flex_grow(1.6)
            .flex_basis(relative(0.0))
            .min_w_0()
            .max_h_full()
            .gap(SPACE_2)
            .child(h_flex()
                .gap(SPACE_2)
                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(t::aurora::quick_play()))
                .child(list_tabs))
            .child(Input::new(&self.search).prefix(PandoraIcon::Search).small())
            .child(v_flex().flex_shrink(1.0).min_h_0().child(rows));

        h_flex()
            .size_full()
            .items_start()
            .gap(SPACE_3)
            .child(playtime_card)
            .child(quick_play_card)
    }
}


impl InstanceQuickplaySubpage {
    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    /// A spinner while the list loads, a note when it is empty, otherwise the rows in a scroll area.
    fn row_list(rows: Option<Vec<AnyElement>>, id: &'static str, cx: &App) -> AnyElement {
        match rows {
            None => h_flex()
                .justify_center()
                .p(SPACE_4)
                .child(Spinner::new().color(cx.theme().muted_foreground))
                .into_any_element(),
            Some(rows) if rows.is_empty() => div()
                .p(SPACE_3)
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(t::common::no_results())
                .into_any_element(),
            Some(rows) => v_flex().id(id).gap(SPACE_2).children(rows).overflow_y_scrollbar().into_any_element(),
        }
    }

    fn world_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let entry = self.instance.read(cx);
        let id = entry.id;
        let name = entry.name.clone();
        let worlds: Option<Vec<InstanceWorldSummary>> = entry.worlds.read(cx).as_ref().map(|worlds| worlds.to_vec());
        let query = self.query(cx);
        let rows = worlds.map(|worlds| {
            worlds
                .iter()
                .filter(|world| query.is_empty() || world.title.to_lowercase().contains(&query))
                .enumerate()
                .map(|(index, world)| self.world_row(index, id, name.clone(), world, cx))
                .collect()
        });
        Self::row_list(rows, "quick-play-worlds", cx)
    }

    fn world_row(&self, index: usize, id: InstanceID, name: SharedString, world: &InstanceWorldSummary, cx: &mut Context<Self>) -> AnyElement {
        let icon = match world.png_icon.as_ref() {
            Some(png_icon) => png_render_cache::render(png_icon.clone(), cx),
            None => gpui::img(ImageSource::Resource(Resource::Embedded("images/default_world.png".into()))),
        };
        let data = self.data.clone();
        let target = world.level_path.file_name().map(|name| name.to_owned()).unwrap_or_default();
        let play = quick_action(("play-world", index), t::aurora::play_world(), cx).on_click(move |_, window, cx| {
            root::start_instance(id, name.clone(), Some(QuickPlayLaunch::Singleplayer(target.clone())), &data, window, cx);
        });
        let detail = div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .truncate()
            .child(SharedString::from(world.subtitle.clone()));
        quick_row(icon, SharedString::from(world.title.clone()), detail.into_any_element(), vec![play.into_any_element()], cx)
            .into_any_element()
    }

    fn server_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let entry = self.instance.read(cx);
        let id = entry.id;
        let name = entry.name.clone();
        let servers: Option<Vec<InstanceServerSummary>> = entry.servers.read(cx).as_ref().map(|servers| servers.to_vec());
        let query = self.query(cx);
        // Servers can be reordered only while the whole list is shown.
        let can_reorder = query.is_empty();
        let rows = servers.map(|servers| {
            let count = servers.len();
            servers
                .iter()
                .enumerate()
                .filter(|(_, server)| query.is_empty() || server.name.to_lowercase().contains(&query))
                .map(|(index, server)| self.server_row(index, count, can_reorder, id, name.clone(), server, cx))
                .collect()
        });
        Self::row_list(rows, "quick-play-servers", cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn server_row(
        &self,
        index: usize,
        count: usize,
        can_reorder: bool,
        id: InstanceID,
        name: SharedString,
        server: &InstanceServerSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hide_server_addresses = InterfaceConfig::get(cx).hide_server_addresses;
        let icon = match server.png_icon.as_ref() {
            Some(png_icon) => png_render_cache::render(png_icon.clone(), cx),
            None => gpui::img(ImageSource::Resource(Resource::Embedded("images/default_world.png".into()))),
        };

        // Address, players and ping on one line; the MOTD stays out of the compact row.
        let theme = cx.theme();
        let mut facts: Vec<AnyElement> = Vec::new();
        if !hide_server_addresses {
            facts.push(div().truncate().child(SharedString::from(server.ip.to_string())).into_any_element());
        }
        if let Some(players) = server.status.as_ref().and_then(|status| status.players.as_ref()) {
            facts.push(h_flex()
                .flex_none()
                .gap(SPACE_1)
                .child(div().size(SPACE_2).bg(theme.success))
                .child(t::aurora::online(&players.online.to_string()))
                .into_any_element());
        }
        if let Some(ping) = server.ping.as_ref() {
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
        if server.status.is_none() {
            facts.push(if server.pinging {
                div().flex_none().child(t::instance::quickplay::pinging()).into_any_element()
            } else {
                div().flex_none().text_color(theme.danger).child(t::instance::quickplay::unable_to_get_status()).into_any_element()
            });
        }
        let mut detail = h_flex().min_w_0().gap(SPACE_1).text_sm().text_color(theme.muted_foreground);
        for (position, fact) in facts.into_iter().enumerate() {
            if position > 0 {
                detail = detail.child(div().flex_none().child("\u{b7}"));
            }
            detail = detail.child(fact);
        }

        let reorder = |button: Button, to: Option<usize>| {
            let backend_handle = self.backend_handle.clone();
            button
                .ghost()
                .compact()
                .small()
                .disabled(!can_reorder || to.is_none())
                .on_click(move |_, _, _| {
                    if let Some(to_index) = to {
                        backend_handle.send(MessageToBackend::ReorderServers { id, from_index: index, to_index });
                    }
                })
        };
        let move_up = reorder(Button::new(("server-up", index)).icon(PandoraIcon::ArrowUp), index.checked_sub(1));
        let move_down = reorder(
            Button::new(("server-down", index)).icon(PandoraIcon::ArrowDown),
            (index + 1 < count).then_some(index + 1),
        );

        let data = self.data.clone();
        let target = OsString::from(server.ip.to_string());
        let join = quick_action(("join-server", index), t::aurora::join(), cx).on_click(move |_, window, cx| {
            root::start_instance(id, name.clone(), Some(QuickPlayLaunch::Multiplayer(target.clone())), &data, window, cx);
        });

        quick_row(
            icon,
            SharedString::from(server.name.clone()),
            detail.into_any_element(),
            vec![move_up.into_any_element(), move_down.into_any_element(), join.into_any_element()],
            cx,
        )
        .into_any_element()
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

/// One Quick play row: a raised tile, darker than its card like the mockup's rows, with the icon, the name over a
/// detail line, then the row's actions.
fn quick_row(icon: Img, title: SharedString, detail: AnyElement, actions: Vec<AnyElement>, cx: &App) -> Div {
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .gap(SPACE_3)
        .p(SPACE_2)
        .bg(cx.theme().sidebar)
        .child(components::icon_frame(icon.size(components::icon_art_size(ICON_ROW)), ICON_ROW, cx))
        .child(v_flex()
            .flex_1()
            .min_w_0()
            .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(title))
            .child(detail))
        .children(actions)
        .child(bevel::overlay(bevel::Bevel::Raised, BEVEL_SM))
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
