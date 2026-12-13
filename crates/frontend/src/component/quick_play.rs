//! The play surface shared by Home and an instance's Overview and Worlds tabs: the Playtime card with its seven-day
//! chart, and Quick play rows for worlds and servers (UI_DESIGN.md).

use std::ffi::OsString;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, InstancePlaytime, InstanceServerSummary, InstanceWorldSummary},
    message::{MessageToBackend, QuickPlayLaunch},
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    spinner::Spinner,
    v_flex,
};

use crate::aurora_ui::theme::lifted;
use crate::{
    aurora_ui::{
        bevel,
        components::{self, ActionKind, action_button},
        tokens::*,
    },
    entity::DataEntities,
    icon::PandoraIcon,
    interface_config::{InterfaceConfig, PlaytimeRange},
    png_render_cache, root,
};

/// The instance a Quick play row launches.
#[derive(Clone)]
pub struct LaunchTarget {
    pub id: InstanceID,
    pub name: SharedString,
}

/// Home and Overview share the same break point. Let the page scroll instead of compressing
/// the chart or giving a short list of recent games its own nested scroll area.
pub fn dashboard(playtime: &InstancePlaytime, scope: Option<SharedString>, quick_play: Div, cx: &App) -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .flex_wrap()
        .items_stretch()
        .gap(SPACE_3)
        .child(playtime_card(playtime, scope, cx).flex_grow(1.0).flex_basis(PLAYTIME_WIDTH).min_w_0())
        .child(quick_play.flex_grow(1.6).flex_basis(QUICK_PLAY_WIDTH).min_w_0())
}

/// The Playtime card: total, sessions and last played (or the running session), and a range-switchable chart
/// (7 days, 30 days, or all-time / past 12 months). `scope` names what the numbers cover, such as "All instances".
pub fn playtime_card(playtime: &InstancePlaytime, scope: Option<SharedString>, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let range = InterfaceConfig::get(cx).playtime_range;
    let sessions: SharedString = match playtime.session_count {
        1 => t::aurora::one_session().into(),
        count => t::aurora::sessions(&count.to_string()).into(),
    };
    let summary: SharedString = if playtime.current_session_secs > 0 {
        format!("{} \u{b7} {}", t::aurora::playing_now(), format_playtime(playtime.current_session_secs)).into()
    } else if let Some(last_played) = playtime.last_played_unix_ms {
        format!(
            "{sessions} \u{b7} {} {}",
            t::aurora::last_played().to_lowercase(),
            format_last_played(last_played).to_lowercase()
        )
        .into()
    } else if playtime.session_count == 0 && playtime.total_secs == 0 {
        t::aurora::not_played_yet().into()
    } else {
        sessions
    };

    let range_tabs = components::tab_strip(cx)
        .child(
            components::tab(
                "playtime-range-7d",
                t::aurora::playtime_range_7d(),
                range == PlaytimeRange::Last7Days,
                cx,
            )
            .on_click(|_, _, cx| {
                if InterfaceConfig::get(cx).playtime_range != PlaytimeRange::Last7Days {
                    InterfaceConfig::get_mut(cx).playtime_range = PlaytimeRange::Last7Days;
                    cx.refresh_windows();
                }
            }),
        )
        .child(
            components::tab(
                "playtime-range-30d",
                t::aurora::playtime_range_30d(),
                range == PlaytimeRange::Last30Days,
                cx,
            )
            .on_click(|_, _, cx| {
                if InterfaceConfig::get(cx).playtime_range != PlaytimeRange::Last30Days {
                    InterfaceConfig::get_mut(cx).playtime_range = PlaytimeRange::Last30Days;
                    cx.refresh_windows();
                }
            }),
        )
        .child(
            components::tab(
                "playtime-range-all",
                t::aurora::playtime_range_all(),
                range == PlaytimeRange::AllTime,
                cx,
            )
            .on_click(|_, _, cx| {
                if InterfaceConfig::get(cx).playtime_range != PlaytimeRange::AllTime {
                    InterfaceConfig::get_mut(cx).playtime_range = PlaytimeRange::AllTime;
                    cx.refresh_windows();
                }
            }),
        );

    let (range_label, range_secs, chart) = match range {
        PlaytimeRange::Last7Days => (
            t::aurora::last_7_days(),
            playtime.last_7_days_secs.iter().sum(),
            playtime_chart_7d(&playtime.last_7_days_secs, cx),
        ),
        PlaytimeRange::Last30Days => (
            t::aurora::last_30_days(),
            playtime.last_30_days_secs.iter().sum(),
            playtime_chart_30d(&playtime.last_30_days_secs, cx),
        ),
        PlaytimeRange::AllTime => {
            let year_sum: u64 = playtime.last_12_months_secs.iter().sum();
            let label = if playtime.total_secs > year_sum {
                t::aurora::past_12_months()
            } else {
                t::aurora::all_time()
            };
            (label, year_sum, playtime_chart_12m(&playtime.last_12_months_secs, cx))
        },
    };

    components::card(cx)
        .flex()
        .flex_col()
        .gap(SPACE_2)
        .child(
            h_flex()
                .gap(SPACE_2)
                .items_baseline()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(t::aurora::playtime()))
                .when_some(scope, |this, scope| {
                    this.child(div().text_sm().text_color(muted).child("\u{b7}"))
                        .child(div().text_sm().text_color(muted).child(scope))
                }),
        )
        .child(
            div()
                .text_3xl()
                .font_weight(FontWeight::BOLD)
                .line_height(relative(1.1))
                .child(format_playtime(playtime.total_secs)),
        )
        .child(div().text_sm().text_color(muted).truncate().child(summary))
        .child(
            h_flex()
                .pt(SPACE_2)
                .gap(SPACE_2)
                .flex_wrap()
                .justify_between()
                .text_sm()
                .child(
                    h_flex()
                        .gap(SPACE_2)
                        .items_center()
                        .child(div().min_w_0().truncate().text_color(muted).child(range_label))
                        .when(range_secs > 0, |row| {
                            row.child(
                                div().flex_none().font_weight(FontWeight::SEMIBOLD).child(format_playtime(range_secs)),
                            )
                        }),
                )
                .child(range_tabs.mr(SPACE_1)),
        )
        // A range without play says so over the empty chart.
        .child(div().relative().flex().flex_col().flex_1().child(chart).when(range_secs == 0, |this| {
            this.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(muted)
                    .child(if playtime.total_secs == 0 {
                        SharedString::from(t::aurora::playtime_empty())
                    } else {
                        t::aurora::no_play_in(&range_label.to_lowercase()).into()
                    }),
            )
        }))
}

/// Several instances' playtime as one: totals and buckets are summed, the latest play wins.
pub fn combined_playtime<'a>(playtimes: impl IntoIterator<Item = &'a InstancePlaytime>) -> InstancePlaytime {
    let mut combined = InstancePlaytime::default();
    for playtime in playtimes {
        combined.total_secs += playtime.total_secs;
        combined.current_session_secs += playtime.current_session_secs;
        combined.session_count += playtime.session_count;
        combined.last_played_unix_ms = combined.last_played_unix_ms.max(playtime.last_played_unix_ms);
        for (day, secs) in combined.last_7_days_secs.iter_mut().zip(playtime.last_7_days_secs) {
            *day += secs;
        }
        for (day, secs) in combined.last_30_days_secs.iter_mut().zip(playtime.last_30_days_secs) {
            *day += secs;
        }
        for (month, secs) in combined.last_12_months_secs.iter_mut().zip(playtime.last_12_months_secs) {
            *month += secs;
        }
    }
    combined
}

/// The last seven days in a sunken chart, oldest on the left. Played days are raised bars labelled with their time;
/// today is in the full theme color, earlier days softer. A day without play is an empty slot on the baseline, so it
/// never looks like a short session. Faint guides mark the busiest day and half of it.
fn playtime_chart_7d(days: &[u64; 7], cx: &App) -> Div {
    let theme = cx.theme();
    let (muted, foreground, color) = (theme.muted_foreground, theme.foreground, theme.primary);
    let busiest = days.iter().copied().max().unwrap_or(0).max(1);
    let today = chrono::Utc::now().date_naive();
    let last = days.len() - 1;

    // An empty chart has no scale to show, so its guide lines go too.
    let has_play = days.iter().any(|secs| *secs > 0);
    let guide =
        |top: DefiniteLength| div().absolute().left_0().right_0().top(top).h(px(1.0)).bg(foreground.opacity(0.08));
    let bars = days.iter().enumerate().map(|(index, secs)| {
        let secs = *secs;
        let is_today = index == last;
        let date = today - chrono::Duration::days((last - index) as i64);
        let tooltip: SharedString = format!("{} \u{b7} {}", date.format("%b %-d"), format_playtime(secs)).into();
        let column = div()
            .id(("playtime-day", index))
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .justify_end()
            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx));
        if secs == 0 {
            return column.child(div().w_full().h(px(2.0)).bg(foreground.opacity(0.15)));
        }
        // Earlier days are the theme color a step darker; today is the color itself, lifted at the top.
        let (top, bottom) = if is_today {
            (lifted(color), color)
        } else {
            (
                Hsla {
                    l: color.l * 0.82,
                    ..color
                },
                Hsla {
                    l: color.l * 0.62,
                    ..color
                },
            )
        };
        let share = (secs as f32 / busiest as f32).max(0.05);
        let label = h_flex()
            .absolute()
            .top(rems(-CHART_LABEL.0))
            .left(rems(-SPACE_6.0))
            .right(rems(-SPACE_6.0))
            .h(CHART_LABEL)
            .justify_center()
            .text_xs()
            .whitespace_nowrap()
            .text_color(if is_today { foreground } else { foreground.opacity(0.85) })
            .when(is_today, |this| this.font_weight(FontWeight::SEMIBOLD))
            .child(short_duration(secs));
        column.child(
            div()
                .relative()
                .w_full()
                .h(relative(share))
                .bg(linear_gradient(180.0, linear_color_stop(top, 0.0), linear_color_stop(bottom, 1.0)))
                .child(label)
                .child(bevel::overlay(bevel::Bevel::Raised, BEVEL_SM)),
        )
    });

    let labels = days.iter().enumerate().map(|(index, _)| {
        let is_today = index == last;
        let date = today - chrono::Duration::days((last - index) as i64);
        let name: SharedString = if is_today {
            t::aurora::today().into()
        } else {
            weekday(date).into()
        };
        div()
            .flex_1()
            .text_xs()
            .text_center()
            .whitespace_nowrap()
            .text_color(if !has_play { muted.opacity(0.45) } else if is_today { foreground } else { muted })
            .when(has_play && is_today, |this| this.font_weight(FontWeight::SEMIBOLD))
            .child(name)
    });

    components::well(cx)
        .flex()
        .flex_col()
        .flex_1()
        .min_h(CHART_HEIGHT)
        .gap(SPACE_2)
        .px(SPACE_3)
        .pt(SPACE_3)
        .pb(SPACE_2)
        .child(
            div().relative().flex_1().pt(CHART_LABEL).child(
                div()
                    .relative()
                    .size_full()
                    .when(has_play, |chart| chart.child(guide(relative(0.0))).child(guide(relative(0.5))))
                    .child(h_flex().size_full().items_end().gap(SPACE_3).children(bars)),
            ),
        )
        .child(h_flex().gap(SPACE_3).children(labels))
}

/// The last 30 UTC days as compact bars with 5 evenly spaced date ticks and hover tooltips.
fn playtime_chart_30d(days: &[u64; 30], cx: &App) -> Div {
    let theme = cx.theme();
    let (muted, foreground, color) = (theme.muted_foreground, theme.foreground, theme.primary);
    let busiest = days.iter().copied().max().unwrap_or(0).max(1);
    let today = chrono::Utc::now().date_naive();
    let last = days.len() - 1;

    // An empty chart has no scale to show, so its guide lines go too.
    let has_play = days.iter().any(|secs| *secs > 0);
    let guide =
        |top: DefiniteLength| div().absolute().left_0().right_0().top(top).h(px(1.0)).bg(foreground.opacity(0.08));
    let bars = days.iter().enumerate().map(|(index, secs)| {
        let secs = *secs;
        let is_today = index == last;
        let date = today - chrono::Duration::days((last - index) as i64);
        let tooltip: SharedString = format!("{} \u{b7} {}", date.format("%b %-d"), format_playtime(secs)).into();
        let column = div()
            .id(("playtime-30d", index))
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .justify_end()
            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx));
        if secs == 0 {
            return column.child(div().w_full().h(px(2.0)).bg(foreground.opacity(0.15)));
        }
        let (top, bottom) = if is_today {
            (lifted(color), color)
        } else {
            (
                Hsla {
                    l: color.l * 0.82,
                    ..color
                },
                Hsla {
                    l: color.l * 0.62,
                    ..color
                },
            )
        };
        let share = (secs as f32 / busiest as f32).max(0.05);
        column.child(
            div()
                .relative()
                .w_full()
                .h(relative(share))
                .bg(linear_gradient(180.0, linear_color_stop(top, 0.0), linear_color_stop(bottom, 1.0)))
                .child(bevel::overlay(bevel::Bevel::Raised, BEVEL_SM)),
        )
    });

    let tick_indices = [0usize, 7, 14, 21, 29];
    let labels = tick_indices.into_iter().map(|index| {
        let is_today = index == last;
        let date = today - chrono::Duration::days((last - index) as i64);
        let name: SharedString = if is_today {
            t::aurora::today().into()
        } else {
            date.format("%b %d").to_string().into()
        };
        div()
            .text_xs()
            .whitespace_nowrap()
            .text_color(if is_today { foreground } else { muted })
            .when(is_today, |this| this.font_weight(FontWeight::SEMIBOLD))
            .child(name)
    });

    components::well(cx)
        .flex()
        .flex_col()
        .flex_1()
        .min_h(CHART_HEIGHT)
        .gap(SPACE_2)
        .px(SPACE_3)
        .pt(SPACE_3)
        .pb(SPACE_2)
        .child(
            div().relative().flex_1().pt(SPACE_2).child(
                div()
                    .relative()
                    .size_full()
                    .when(has_play, |chart| chart.child(guide(relative(0.0))).child(guide(relative(0.5))))
                    .child(h_flex().size_full().items_end().gap(px(3.0)).children(bars)),
            ),
        )
        .child(h_flex().justify_between().children(labels))
}

/// The last 12 UTC calendar months as bars, oldest on the left, current month highlighted.
fn playtime_chart_12m(months: &[u64; 12], cx: &App) -> Div {
    use chrono::Datelike;

    let theme = cx.theme();
    let (muted, foreground, color) = (theme.muted_foreground, theme.foreground, theme.primary);
    let busiest = months.iter().copied().max().unwrap_or(0).max(1);
    let today = chrono::Utc::now().date_naive();
    let current_abs = today.year() * 12 + (today.month() as i32 - 1);
    let last = months.len() - 1;

    let month_ym = |index: usize| -> (i32, u32) {
        let abs = current_abs - (last - index) as i32;
        let year = abs.div_euclid(12);
        let month = (abs.rem_euclid(12) + 1) as u32;
        (year, month)
    };

    // An empty chart has no scale to show, so its guide lines go too.
    let has_play = months.iter().any(|secs| *secs > 0);
    let guide =
        |top: DefiniteLength| div().absolute().left_0().right_0().top(top).h(px(1.0)).bg(foreground.opacity(0.08));
    let bars = months.iter().enumerate().map(|(index, secs)| {
        let secs = *secs;
        let is_current = index == last;
        let (year, month) = month_ym(index);
        let tooltip: SharedString =
            format!("{} {year} \u{b7} {}", short_month(month), format_playtime(secs)).into();
        let column = div()
            .id(("playtime-12m", index))
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .justify_end()
            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx));
        if secs == 0 {
            return column.child(div().w_full().h(px(2.0)).bg(foreground.opacity(0.15)));
        }
        let (top, bottom) = if is_current {
            (lifted(color), color)
        } else {
            (
                Hsla {
                    l: color.l * 0.82,
                    ..color
                },
                Hsla {
                    l: color.l * 0.62,
                    ..color
                },
            )
        };
        let share = (secs as f32 / busiest as f32).max(0.05);
        column.child(
            div()
                .relative()
                .w_full()
                .h(relative(share))
                .bg(linear_gradient(180.0, linear_color_stop(top, 0.0), linear_color_stop(bottom, 1.0)))
                .child(bevel::overlay(bevel::Bevel::Raised, BEVEL_SM)),
        )
    });

    let labels = (0..months.len()).map(|index| {
        let is_current = index == last;
        let (_, month) = month_ym(index);
        div()
            .flex_1()
            .text_xs()
            .text_center()
            .whitespace_nowrap()
            .text_color(if is_current { foreground } else { muted })
            .when(is_current, |this| this.font_weight(FontWeight::SEMIBOLD))
            .child(short_month(month))
    });

    components::well(cx)
        .flex()
        .flex_col()
        .flex_1()
        .min_h(CHART_HEIGHT)
        .gap(SPACE_2)
        .px(SPACE_3)
        .pt(SPACE_3)
        .pb(SPACE_2)
        .child(
            div().relative().flex_1().pt(SPACE_2).child(
                div()
                    .relative()
                    .size_full()
                    .when(has_play, |chart| chart.child(guide(relative(0.0))).child(guide(relative(0.5))))
                    .child(h_flex().size_full().items_end().gap(SPACE_1).children(bars)),
            ),
        )
        .child(h_flex().gap(SPACE_1).children(labels))
}

fn short_month(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

/// A day's playtime in a bar label: "2h 5m", "2h", "45m" or "<1m".
fn short_duration(secs: u64) -> SharedString {
    let (hours, minutes) = (secs / 3600, (secs % 3600) / 60);
    match (hours, minutes) {
        (0, 0) => format!("<1{}", t::time::m()).into(),
        (0, minutes) => format!("{minutes}{}", t::time::m()).into(),
        (hours, 0) => format!("{hours}{}", t::time::h()).into(),
        (hours, minutes) => format!("{hours}{} {minutes}{}", t::time::h(), t::time::m()).into(),
    }
}

/// The short weekday name of a (UTC) day.
fn weekday(date: chrono::NaiveDate) -> &'static str {
    use chrono::Datelike;
    match date.weekday() {
        chrono::Weekday::Mon => t::aurora::weekday_mon(),
        chrono::Weekday::Tue => t::aurora::weekday_tue(),
        chrono::Weekday::Wed => t::aurora::weekday_wed(),
        chrono::Weekday::Thu => t::aurora::weekday_thu(),
        chrono::Weekday::Fri => t::aurora::weekday_fri(),
        chrono::Weekday::Sat => t::aurora::weekday_sat(),
        chrono::Weekday::Sun => t::aurora::weekday_sun(),
    }
}

/// The Worlds | Servers strip of a Quick play card.
pub fn list_tabs(
    showing_servers: bool,
    on_select: impl Fn(bool, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> Div {
    let worlds = on_select.clone();
    components::tab_strip(cx)
        .child(
            components::tab("show-worlds", t::instance::worlds(), !showing_servers, cx)
                .on_click(move |_, window, cx| worlds(false, window, cx)),
        )
        .child(
            components::tab("show-servers", t::instance::servers(), showing_servers, cx)
                .on_click(move |_, window, cx| on_select(true, window, cx)),
        )
}

/// An unfiltered library needs different guidance from a search with no matches.
fn empty_library(servers: bool, cx: &App) -> Div {
    use crate::aurora_ui::block_art::{Block, block_art};

    let (art, title, hint) = if servers {
        (
            gpui_component::Icon::new(PandoraIcon::Server).size(ICON_ROW).into_any_element(),
            t::aurora::no_servers(),
            t::aurora::no_servers_hint(),
        )
    } else {
        (
            block_art(Block::Grass, cx).into_any_element(),
            t::aurora::no_worlds(),
            t::aurora::no_worlds_hint(),
        )
    };
    v_flex()
        .flex_grow(1.0)
        .items_center()
        .justify_center()
        .text_center()
        .py(SPACE_6)
        .gap(SPACE_2)
        .child(components::icon_frame(art, ICON_LIST, cx))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(div().text_sm().text_color(cx.theme().muted_foreground).child(hint))
}

/// The caller owns scrolling so short previews can flow with the surrounding page.
pub fn row_list(rows: Option<Vec<AnyElement>>, servers: bool, cx: &App) -> AnyElement {
    match rows {
        None => h_flex()
            .flex_grow(1.0)
            .justify_center()
            .p(SPACE_4)
            .child(Spinner::new().color(cx.theme().muted_foreground))
            .into_any_element(),
        Some(rows) if rows.is_empty() => empty_library(servers, cx).into_any_element(),
        Some(rows) => v_flex().gap(SPACE_2).children(rows).into_any_element(),
    }
}

/// A world row with Play (and an optional Backups action on the Worlds tab). With `show_instance`, the detail line
/// names the instance the world belongs to.
pub fn world_row(
    key: usize,
    target: &LaunchTarget,
    world: &InstanceWorldSummary,
    show_instance: bool,
    show_backups: bool,
    data: &DataEntities,
    cx: &mut App,
) -> AnyElement {
    let icon = match world.png_icon.as_ref() {
        Some(png_icon) => png_render_cache::render(png_icon.clone(), cx),
        None => gpui::img(ImageSource::Resource(Resource::Embedded("images/default_world.png".into()))),
    };
    let (id, name, data) = (target.id, target.name.clone(), data.clone());
    let level = world.level_path.file_name().map(|name| name.to_owned()).unwrap_or_default();
    let mut actions: Vec<AnyElement> = Vec::new();
    if show_backups
        && let Some(world_dir) = world.level_path.file_name().and_then(|n| n.to_str())
    {
        let world_dir: std::sync::Arc<str> = std::sync::Arc::from(world_dir);
        let world_title: SharedString = world.title.to_string().into();
        let backend_handle = data.backend_handle.clone();
        actions.push(
            Button::new(("world-backups", key))
                .compact()
                .small()
                .icon(PandoraIcon::Archive)
                .label(t::aurora::world_backups_short())
                .tooltip(t::aurora::world_backups_button())
                .on_click(move |_, window, cx| {
                    crate::modals::world_backups::open_world_backups_modal(
                        id,
                        world_dir.clone(),
                        world_title.clone(),
                        backend_handle.clone(),
                        window,
                        cx,
                    );
                })
                .into_any_element(),
        );
    }
    let play = quick_action(("play-world", key), t::aurora::play_world(), cx).on_click(move |_, window, cx| {
        root::start_instance(id, name.clone(), Some(QuickPlayLaunch::Singleplayer(level.clone())), &data, window, cx);
    });
    actions.push(play.into_any_element());
    let detail = if show_instance {
        h_flex()
            .min_w_0()
            .gap(SPACE_1)
            .text_sm()
            .child(div().truncate().text_color(cx.theme().foreground.opacity(0.85)).child(target.name.clone()))
            .child(div().flex_none().text_color(cx.theme().muted_foreground).child("\u{b7}"))
            .child(div().flex_none().text_color(cx.theme().muted_foreground).child(format_last_played(world.last_played)))
            .into_any_element()
    } else {
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .truncate()
            .child(t::aurora::world_played(&format_last_played(world.last_played)))
            .into_any_element()
    };
    quick_row(
        ("world-title", key),
        icon,
        world.title.to_string().into(),
        detail,
        actions,
        cx,
    )
    .into_any_element()
}

/// Up and down arrows for a server row, when the list can be reordered.
pub struct ServerReorder {
    pub index: usize,
    pub count: usize,
    pub enabled: bool,
    pub backend_handle: BackendHandle,
}

/// A server row with Join: address, players and ping on one line; the MOTD stays out of the compact row.
pub fn server_row(
    key: usize,
    target: &LaunchTarget,
    server: &InstanceServerSummary,
    show_instance: bool,
    reorder: Option<ServerReorder>,
    data: &DataEntities,
    cx: &mut App,
) -> AnyElement {
    let icon = match server.png_icon.as_ref() {
        Some(png_icon) => png_render_cache::render(png_icon.clone(), cx),
        None => gpui::img(ImageSource::Resource(Resource::Embedded("images/default_world.png".into()))),
    };

    let theme = cx.theme();
    let mut facts: Vec<AnyElement> = Vec::new();
    if show_instance {
        facts.push(div().truncate().child(target.name.clone()).into_any_element());
    }
    let generic_name = server.name.trim().eq_ignore_ascii_case("Minecraft Server");
    if !InterfaceConfig::get(cx).hide_server_addresses && !generic_name && *server.name != *server.ip {
        facts.push(div().truncate().child(SharedString::from(server.ip.to_string())).into_any_element());
    }
    if let Some(players) = server.status.as_ref().and_then(|status| status.players.as_ref()) {
        facts.push(
            h_flex()
                .flex_none()
                .gap(SPACE_1)
                .child(div().size(SPACE_2).bg(if players.online > 0 { theme.success } else { theme.muted_foreground }))
                .child(t::aurora::online(&players.online.to_string()))
                .into_any_element(),
        );
    }
    let deferred = cx.global::<crate::entity::GameplayActivity>().defer_network;
    if let Some(ping) = server.ping.as_ref() {
        let millis = ping.as_millis();
        let color = if millis < 80 {
            theme.success
        } else if millis < 160 {
            theme.warning
        } else {
            theme.danger
        };
        let label = format!("{millis} ms");
        facts.push(if deferred {
            div().flex_none().text_color(color).child(label).into_any_element()
        } else {
            super::server_connection::button(key, target.id, server, &data.backend_handle, label, color)
        });
    } else {
        facts.push(if deferred {
            div().flex_none().child(t::aurora::server_ping_paused()).into_any_element()
        } else if server.pinging {
            div().flex_none().child(t::instance::quickplay::pinging()).into_any_element()
        } else {
            super::server_connection::button(
                key, target.id, server, &data.backend_handle, t::aurora::retry_ping().to_string(), theme.warning,
            )
        });
    }
    let mut detail = h_flex()
        .min_w_0()
        .overflow_hidden()
        .gap(SPACE_1)
        .text_sm()
        .text_color(theme.muted_foreground);
    for (position, fact) in facts.into_iter().enumerate() {
        if position > 0 {
            detail = detail.child(div().flex_none().child("\u{b7}"));
        }
        detail = detail.child(fact);
    }

    let mut actions = Vec::new();
    if let Some(reorder) = reorder {
        let id = target.id;
        let arrow = |button: Button, to: Option<usize>| {
            let backend_handle = reorder.backend_handle.clone();
            let from_index = reorder.index;
            button
                .ghost()
                .compact()
                .small()
                .disabled(!reorder.enabled || to.is_none())
                .on_click(move |_, _, _| {
                    if let Some(to_index) = to {
                        backend_handle.send(MessageToBackend::ReorderServers {
                            id,
                            from_index,
                            to_index,
                        });
                    }
                })
        };
        let up = reorder.index.checked_sub(1);
        let down = (reorder.index + 1 < reorder.count).then_some(reorder.index + 1);
        actions.push(
            h_flex()
                .gap(SPACE_HALF)
                .mr(SPACE_1)
                .child(arrow(Button::new(("server-up", key)).icon(PandoraIcon::ArrowUp), up))
                .child(arrow(Button::new(("server-down", key)).icon(PandoraIcon::ArrowDown), down))
                .into_any_element(),
        );
    }

    let is_favourite = InterfaceConfig::get(cx).is_favourite_server(&server.ip);
    let fav_ip = server.ip.to_string();
    let fav_button = Button::new(("server-fav", key))
        .ghost()
        .compact()
        .small()
        .icon(PandoraIcon::favourite(is_favourite, cx))
        .tooltip(if is_favourite {
            t::aurora::server_favourite_remove()
        } else {
            t::aurora::server_favourite_add()
        })
        .on_click(move |_, _, cx| {
            InterfaceConfig::get_mut(cx).toggle_favourite_server(&fav_ip);
            cx.refresh_windows();
        });
    actions.push(fav_button.selected(is_favourite).into_any_element());

    let (id, name, data) = (target.id, target.name.clone(), data.clone());
    let address = OsString::from(server.ip.to_string());
    actions.push(
        quick_action(("join-server", key), t::aurora::join(), cx)
            .on_click(move |_, window, cx| {
                root::start_instance(
                    id,
                    name.clone(),
                    Some(QuickPlayLaunch::Multiplayer(address.clone())),
                    &data,
                    window,
                    cx,
                );
            })
            .into_any_element(),
    );

    let hide_address = InterfaceConfig::get(cx).hide_server_addresses;
    let title: SharedString = if server.name.trim().eq_ignore_ascii_case("Minecraft Server") && !hide_address {
        server.ip.to_string().into()
    } else {
        server.name.to_string().into()
    };
    quick_row(("server-title", key), icon, title, detail.into_any_element(), actions, cx).into_any_element()
}

/// One Quick play row: a raised tile, darker than its card like the mockup's rows, with the icon, the name over a
/// detail line, then the row's actions.
fn quick_row(
    title_id: impl Into<ElementId>,
    icon: Img,
    title: SharedString,
    detail: AnyElement,
    actions: Vec<AnyElement>,
    cx: &App,
) -> Div {
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .gap(SPACE_3)
        .p(SPACE_2)
        .bg(cx.theme().sidebar)
        .child(components::icon_frame(icon.size_full(), ICON_ROW, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .id(title_id)
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(title.clone())
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(title.clone()).build(window, cx)
                        }),
                )
                .child(detail),
        )
        .children(actions)
        .child(bevel::overlay_glazed(bevel::Bevel::Raised, BEVEL_SM, bevel::Glaze::Satin, cx.theme().sidebar))
}

/// A row's Play or Join: neutral, so the page's one solid accent stays the main Play button.
fn quick_action(id: impl Into<ElementId>, label: &'static str, cx: &App) -> Stateful<Div> {
    action_button(id, ActionKind::Neutral, CONTROL_SM, cx)
        .text_sm()
        .child(PandoraIcon::PlayFilled)
        .child(label)
}

/// "Today", "Yesterday", "3 days ago" or the date ("Nov 5", with the year when not this one),
/// from a Unix time in milliseconds.
pub fn format_last_played(unix_ms: i64) -> SharedString {
    let Some(played) = chrono::DateTime::from_timestamp_millis(unix_ms) else {
        return t::aurora::never_played().into();
    };
    let days = (chrono::Utc::now().date_naive() - played.date_naive()).num_days();
    match days {
        ..=0 => t::aurora::today().into(),
        1 => t::aurora::yesterday().into(),
        2..=30 => t::aurora::days_ago(&days.to_string()).into(),
        _ => {
            use chrono::Datelike;
            let played = played.with_timezone(&chrono::Local);
            let format = if played.year() == chrono::Local::now().year() { "%b %-d" } else { "%b %-d, %Y" };
            played.format(format).to_string().into()
        }
    }
}

/// "20h 59m" or "40m": a total without seconds, for summaries.
pub fn format_hours_minutes(total_secs: u64) -> SharedString {
    let (hours, minutes) = (total_secs / 3600, (total_secs % 3600) / 60);
    if hours > 0 {
        format!("{hours}{} {minutes}{}", t::time::h(), t::time::m()).into()
    } else {
        format!("{}{}", minutes.max(1), t::time::m()).into()
    }
}

pub fn format_playtime(total_secs: u64) -> SharedString {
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
