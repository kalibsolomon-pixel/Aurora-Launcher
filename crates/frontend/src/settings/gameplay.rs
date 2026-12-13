use std::rc::Rc;

use bridge::{
    handle::BackendHandle,
    message::{DownloadSession, GameplayControl, MessageToBackend},
};
use gpui::*;
use gpui_component::{
    Disableable,
    select::{Select, SelectEvent, SelectState},
    switch::Switch,
};
use schema::backend_config::{CompetitiveConfig, DownloadLimit};

use super::{SettingGroup, SettingItem, SettingItemWidget, SettingPage};
use crate::component::named_dropdown::{DropdownName, NamedDropdown, NamedDropdownItem};

/// A regular settings read can be queued behind the download the player wants to slow down.
/// Keep this small snapshot across windows. The backend may coalesce several rapid changes.
pub(crate) struct CompetitivePreferences {
    backend: BackendHandle,
    saved: Option<CompetitiveConfig>,
    pending: Option<CompetitiveConfig>,
    before_preset: Option<CompetitiveConfig>,
}

impl Global for CompetitivePreferences {}

impl CompetitivePreferences {
    pub(crate) fn new(backend: BackendHandle) -> Self {
        Self {
            backend,
            saved: None,
            pending: None,
            before_preset: None,
        }
    }

    fn change(&mut self, change: impl FnOnce(&mut CompetitiveConfig)) {
        let Some(mut config) = self.current() else {
            return;
        };
        change(&mut config);
        if self.current() == Some(config) {
            return;
        }
        self.before_preset = None;
        self.save(config);
    }

    fn save(&mut self, config: CompetitiveConfig) {
        self.pending = Some(config);
        self.backend.send(MessageToBackend::GameplayControl(GameplayControl::Save(config)));
    }

    fn toggle_preset(&mut self) {
        let Some(current) = self.current() else {
            return;
        };
        if current != current.match_preset() {
            self.before_preset = Some(current);
            self.save(current.match_preset());
        } else if let Some(previous) = self.before_preset {
            self.save(previous);
        }
    }

    fn change_session(&self, session: DownloadSession, current: DownloadLimit) {
        self.backend
            .send(MessageToBackend::GameplayControl(GameplayControl::SessionLimit(DownloadSession {
                current,
                ..session
            })));
    }

    pub(super) fn current(&self) -> Option<CompetitiveConfig> {
        self.pending.or(self.saved)
    }

    pub(crate) fn receive(&mut self, saved: CompetitiveConfig, requested: Option<CompetitiveConfig>) -> bool {
        let before = self.current();
        self.saved = Some(saved);
        if self.pending == requested {
            self.pending = None;
        }
        // Discard undo after a successful restore, a failed apply or an external edit.
        // Keep it if the restore itself failed so the player can try again.
        if self.pending.is_none() && self.before_preset.is_some_and(|previous| saved != previous.match_preset()) {
            self.before_preset = None;
        }
        before != self.current()
    }
}

pub(super) fn create_page(_cx: &mut App) -> SettingPage {
    SettingPage {
        id: "gameplay",
        title: t::aurora::gameplay,
        symbol: "performance",
        groups: vec![
            SettingGroup {
                title: None,
                items: vec![
                    match_preset(),
                    toggle(
                        "competitive-mode",
                        t::aurora::competitive_mode,
                        t::aurora::competitive_mode_desc,
                        false,
                        |cfg| &mut cfg.enabled,
                    ),
                    toggle(
                        "multiplayer-quick-play-only",
                        t::aurora::multiplayer_quick_play_only,
                        t::aurora::multiplayer_quick_play_only_desc,
                        true,
                        |cfg| &mut cfg.multiplayer_quick_play_only,
                    ),
                    toggle("quiet-launcher", t::aurora::quiet_launcher, t::aurora::quiet_launcher_desc, true, |cfg| {
                        &mut cfg.quiet_launcher
                    }),
                    toggle(
                        "skip-live-output",
                        t::aurora::skip_live_output,
                        t::aurora::skip_live_output_desc,
                        true,
                        |cfg| &mut cfg.skip_live_output,
                    ),
                    #[cfg(windows)]
                    toggle(
                        "prioritize-game",
                        t::aurora::prioritize_game,
                        t::aurora::prioritize_game_desc,
                        true,
                        |cfg| &mut cfg.prioritize_game,
                    ),
                ]
                .into(),
                searched_items: None,
            },
            SettingGroup {
                title: Some(t::aurora::in_game_network),
                items: vec![
                    toggle("defer-network", t::aurora::defer_network, t::aurora::defer_network_desc, true, |cfg| {
                        &mut cfg.defer_network
                    }),
                    SettingItem {
                        title: t::aurora::download_limit,
                        description: t::aurora::download_limit_desc,
                        widget: download_limit(),
                        ..Default::default()
                    },
                ]
                .into(),
                searched_items: None,
            },
            #[cfg(windows)]
            activity_check(_cx),
            SettingGroup {
                title: Some(t::aurora::launcher_window),
                items: vec![super::appearance::hide_main_window(false)].into(),
                searched_items: None,
            },
            #[cfg(windows)]
            windows_settings(),
        ]
        .into(),
        searched_groups: None,
    }
}

#[cfg(windows)]
fn activity_check(cx: &mut App) -> SettingGroup {
    let view = cx.new(|_| ActivityCheck::default());
    SettingGroup {
        title: Some(t::aurora::system_activity),
        items: vec![SettingItem {
            title: t::aurora::system_activity,
            description: t::aurora::system_activity_desc,
            widget: SettingItemWidget::FullWidth(Rc::new(move |_, _| view.clone().into_any_element())),
            ..Default::default()
        }]
        .into(),
        searched_items: None,
    }
}

#[cfg(windows)]
#[derive(Default)]
struct ActivityCheck {
    latest: Option<ActivitySample>,
    previous: Option<ActivitySample>,
    task: Option<Task<()>>,
}

#[cfg(windows)]
struct ActivitySample {
    time: String,
    activity: aurora::system_activity::Activity,
    apps: Option<aurora::system_activity::apps::Reading>,
}

#[cfg(windows)]
impl ActivitySample {
    fn readings(&self) -> [Option<String>; 9] {
        use crate::entity::traffic_rate_label as rate;
        use aurora::system_activity::Connection;

        let result = &self.activity;
        let traffic = result.network;
        let connection = traffic.map(|network| match network.connection {
            Connection::Ethernet => t::aurora::adapter_ethernet(),
            Connection::Wifi => t::aurora::adapter_wifi(),
            Connection::Other => t::aurora::adapter_other(),
            Connection::Multiple => t::aurora::adapter_multiple(),
        });
        [
            result.busy_percent.map(|p| format!("{p}%")),
            result.launcher_percent.map(|p| {
                if p > 0.0 && p < 0.1 {
                    "<0.1%".into()
                } else {
                    format!("{p:.1}%")
                }
            }),
            result.memory.map(|m| format!("{:.1} GiB", m.available_mib as f64 / 1024.0)),
            connection.map(str::to_owned),
            traffic.map(|n| rate(n.received_mbps)),
            traffic.map(|n| rate(n.sent_mbps)),
            result.content_mbps.map(rate),
            traffic.map(|n| n.errors.to_string()),
            traffic.map(|n| n.discards.to_string()),
        ]
    }
}

#[cfg(windows)]
impl ActivityCheck {
    fn record(&mut self, sample: ActivitySample) {
        self.previous = self.latest.replace(sample);
        if let Some(previous) = &mut self.previous {
            previous.apps = None;
        }
    }

    fn sample(&mut self, include_apps: bool, cx: &mut Context<Self>) {
        use aurora::system_activity::{Counters, apps::Snapshot};

        if self.task.is_some() {
            return;
        }
        let executor = cx.background_executor().clone();
        let sample = cx.background_executor().spawn(async move {
            let start = Counters::read();
            let before = include_apps.then(Snapshot::read);
            executor.timer(std::time::Duration::from_secs(2)).await;
            let end = Counters::read();
            let apps = before.map(|before| Snapshot::read().compare(before, &start, &end));
            ActivitySample {
                time: chrono::Local::now().format("%H:%M:%S").to_string(),
                activity: end.activity_since(&start),
                apps,
            }
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = sample.await;
            let _ = this.update(cx, |view, cx| {
                view.record(result);
                view.task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(windows)]
impl Render for ActivityCheck {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::aurora_ui::tokens::{SPACE_1, SPACE_2};
        use gpui::prelude::*;
        use gpui_component::{ActiveTheme, Sizable, button::Button, h_flex, v_flex};

        let busy = self.task.is_some();
        let mut body = v_flex().gap(SPACE_2).child(
            h_flex()
                .gap(SPACE_2)
                .flex_wrap()
                .child(
                    Button::new("sample-system-activity")
                        .small()
                        .disabled(busy)
                        .label(if busy {
                            t::aurora::sampling_activity()
                        } else if self.latest.is_some() {
                            t::aurora::check_activity_again()
                        } else {
                            t::aurora::check_activity()
                        })
                        .on_click(cx.listener(|view, _, _, cx| view.sample(false, cx))),
                )
                .child(
                    Button::new("sample-app-cpu")
                        .small()
                        .disabled(busy)
                        .label(t::aurora::check_app_cpu())
                        .on_click(cx.listener(|view, _, _, cx| view.sample(true, cx))),
                )
                .when(self.latest.is_some(), |buttons| {
                    buttons.child(
                        Button::new("clear-activity")
                            .small()
                            .disabled(busy)
                            .label(t::aurora::clear_activity())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.latest = None;
                                view.previous = None;
                                cx.notify();
                            })),
                    )
                })
                .child(
                    Button::new("open-task-manager")
                        .small()
                        .disabled(busy)
                        .label(t::aurora::open_task_manager())
                        .on_click(|_, window, cx| {
                            use gpui_component::{WindowExt, notification::Notification};
                            let opened = cx.background_executor().spawn(async {
                                aurora::system_activity::task_manager_command()
                                    .and_then(|mut command| command.spawn())
                                    .is_ok()
                            });
                            window
                                .spawn(cx, async move |cx| {
                                    if !opened.await {
                                        let _ = cx.update(|window, cx| {
                                            window.push_notification(
                                                Notification::warning(t::aurora::task_manager_failed()),
                                                cx,
                                            );
                                        });
                                    }
                                })
                                .detach();
                        }),
                ),
        );
        if let Some(sample) = &self.latest {
            let muted = cx.theme().muted_foreground;
            let result = &sample.activity;
            let traffic = result.network;
            let labels = [
                t::aurora::cpu_load(),
                t::aurora::launcher_cpu(),
                t::aurora::available_memory(),
                t::aurora::active_adapter(),
                t::aurora::receiving(),
                t::aurora::sending(),
                t::aurora::launcher_downloads(),
                t::aurora::adapter_errors(),
                t::aurora::adapter_discards(),
            ];
            let row = |label: &'static str, current: String, previous: Option<String>| {
                h_flex()
                    .w_full()
                    .gap(SPACE_2)
                    .text_sm()
                    .child(div().flex_1().text_color(muted).child(label))
                    .when_some(previous, |row, value| {
                        row.child(div().flex_1().text_right().text_color(muted).child(value))
                    })
                    .child(div().flex_1().text_right().font_weight(FontWeight::MEDIUM).child(current))
            };
            let mut readings = v_flex().w_full().gap(SPACE_1).child(
                row(
                    t::aurora::activity_reading(),
                    t::aurora::activity_latest(&sample.time).to_string(),
                    self.previous.as_ref().map(|p| t::aurora::activity_previous(&p.time).to_string()),
                )
                .pb(SPACE_1)
                .border_b_1()
                .border_color(cx.theme().border),
            );
            let previous = self.previous.as_ref().map(ActivitySample::readings);
            let show = |value: Option<String>| value.unwrap_or_else(|| t::aurora::activity_unknown().into());
            for (index, (label, current)) in labels.into_iter().zip(sample.readings()).enumerate() {
                readings = readings.child(row(label, show(current), previous.as_ref().map(|p| show(p[index].clone()))));
            }
            body = body.child(readings);
            if let Some(apps) = &sample.apps {
                use aurora::system_activity::apps::Reading;
                let mut section = v_flex()
                    .w_full()
                    .gap(SPACE_1)
                    .text_sm()
                    .child(div().font_weight(FontWeight::MEDIUM).child(t::aurora::busy_apps()));
                match apps {
                    Reading::Unavailable => section = section.child(t::aurora::busy_apps_unknown()),
                    Reading::Measured(apps) if apps.is_empty() => section = section.child(t::aurora::busy_apps_idle()),
                    Reading::Measured(apps) => {
                        for app in apps {
                            section = section.child(
                                h_flex()
                                    .w_full()
                                    .gap(SPACE_2)
                                    .child(div().flex_1().min_w_0().truncate().child(app.name.clone()))
                                    .child(format!("{:.1}%", app.percent)),
                            );
                        }
                    },
                }
                body = body.child(section);
            }
            let advice = if traffic.is_some_and(|n| n.errors > 0 || n.discards > 0) {
                t::aurora::adapter_advice()
            } else if traffic.is_none() {
                t::aurora::adapter_unavailable()
            } else if result.content_mbps.is_some_and(|rate| rate > 0.0) {
                t::aurora::launcher_downloads_advice()
            } else {
                t::aurora::activity_advice()
            };
            body = body.child(div().text_sm().text_color(muted).child(advice));
        }
        body
    }
}

#[cfg(windows)]
fn windows_settings() -> SettingGroup {
    use gpui_component::{Sizable, button::Button};

    fn shortcut(uri: &'static str, title: fn() -> &'static str, description: fn() -> &'static str) -> SettingItem {
        SettingItem {
            title,
            description,
            widget: SettingItemWidget::Any(Rc::new(move |_, _| {
                Button::new(uri)
                    .small()
                    .label(t::aurora::open_windows_settings())
                    .accessibility_label(format!("{} · {}", t::aurora::open_windows_settings(), title()))
                    .on_click(move |_, _, cx| cx.open_url(uri))
                    .into_any_element()
            })),
            ..Default::default()
        }
    }

    SettingGroup {
        title: Some(t::aurora::windows_settings),
        items: vec![
            shortcut("ms-settings:gaming-gamemode", t::aurora::game_mode, t::aurora::game_mode_desc),
            shortcut("ms-settings:gaming-gamedvr", t::aurora::captures, t::aurora::captures_desc),
            shortcut("ms-settings:startupapps", t::aurora::startup_apps, t::aurora::startup_apps_desc),
            shortcut("ms-settings:network-status", t::aurora::network_status, t::aurora::network_status_desc),
            shortcut(
                "ms-settings:delivery-optimization-advanced",
                t::aurora::update_bandwidth,
                t::aurora::update_bandwidth_desc,
            ),
        ]
        .into(),
        searched_items: None,
    }
}

fn match_preset() -> SettingItem {
    use gpui_component::{Sizable, button::Button};
    SettingItem {
        title: t::aurora::match_preset,
        description: t::aurora::match_preset_desc,
        widget: SettingItemWidget::Competitive(
            false,
            Rc::new(|config, _, cx| {
                let undo = cx.global::<CompetitivePreferences>().before_preset.is_some();
                let applied = config == config.match_preset();
                let label = if !applied {
                    t::aurora::apply_match_preset()
                } else if undo {
                    t::aurora::undo_match_preset()
                } else {
                    t::aurora::match_preset_applied()
                };
                Button::new("match-preset")
                    .small()
                    .label(label)
                    .disabled(applied && !undo)
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.global_mut::<CompetitivePreferences>().toggle_preset();
                        cx.notify();
                    }))
                    .into_any_element()
            }),
        ),
        ..Default::default()
    }
}

fn toggle(
    id: &'static str,
    title: fn() -> &'static str,
    description: fn() -> &'static str,
    dependent: bool,
    field: fn(&mut CompetitiveConfig) -> &mut bool,
) -> SettingItem {
    SettingItem {
        title,
        description,
        widget: SettingItemWidget::Competitive(
            dependent,
            Rc::new(move |mut config, _, cx| {
                let switch = Switch::new(id)
                    .accessibility_label(title())
                    .checked(*field(&mut config))
                    .disabled(dependent && !config.enabled)
                    .on_click(cx.listener(move |_, value, _, cx| {
                        cx.global_mut::<CompetitivePreferences>().change(|config| *field(config) = *value);
                        cx.notify();
                    }));
                if dependent || !config.enabled {
                    return switch.into_any_element();
                }
                use gpui::prelude::*;
                use gpui_component::{ActiveTheme, h_flex};
                let active = cx.global::<crate::entity::GameplayActivity>().session.is_some();
                let (label, color) = if active {
                    (t::aurora::competitive_active(), cx.theme().success)
                } else {
                    (t::aurora::competitive_ready(), cx.theme().muted_foreground)
                };
                h_flex()
                    .gap(crate::aurora_ui::tokens::SPACE_2)
                    .child(div().text_sm().text_color(color).child(label))
                    .child(switch)
                    .into_any_element()
            }),
        ),
        ..Default::default()
    }
}

fn speed_name(limit: DownloadLimit) -> DropdownName {
    match (limit, limit.kbps()) {
        (DownloadLimit::AfterPlay, _) => DropdownName::translated(t::aurora::download_after_play),
        (_, Some(rate)) => DropdownName::new(crate::entity::download_rate_label(rate)),
        (_, None) => DropdownName::translated(t::aurora::download_unlimited),
    }
}

fn speed_options() -> impl Iterator<Item = NamedDropdownItem<DownloadLimit>> {
    use DownloadLimit::*;
    [AfterPlay, Kbps250, Kbps500, Mbps1, Mbps2, Mbps5, Mbps10, Unlimited]
        .into_iter()
        .map(|item| NamedDropdownItem {
            name: speed_name(item),
            item,
        })
}

/// Let a player unblock a launch, review or install while its modal covers the main window.
pub(crate) fn download_panel(id: impl Into<ElementId>, cx: &App) -> Option<Div> {
    use gpui_component::ActiveTheme;
    let session = cx.global::<crate::entity::GameplayActivity>().session?;
    let label = if session.current == DownloadLimit::AfterPlay {
        t::aurora::active_download_wait().to_string()
    } else if let Some(rate) = session.current.kbps() {
        t::aurora::active_download_limit(&crate::entity::download_rate_label(rate)).to_string()
    } else {
        t::aurora::active_download_unlimited().to_string()
    };
    Some(
        div()
            .flex()
            .flex_col()
            .items_start()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .whitespace_normal()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(SessionSpeed { id: id.into(), session }),
    )
}

#[derive(IntoElement)]
struct SessionSpeed {
    id: ElementId,
    session: DownloadSession,
}

impl RenderOnce for SessionSpeed {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use gpui::prelude::*;
        use gpui_component::{Sizable, h_flex};

        let session = self.session;
        let key = SharedString::from(format!("session-speed:{:?}:{}", self.id, session.id));
        let state = speed_state(key, session.current, Some(session), window, cx);
        // Progress windows can be shorter than the list of speeds.
        let menu_height = (window.viewport_size().height - px(32.0)).clamp(px(72.0), px(280.0));
        h_flex().gap_2().flex_wrap().text_sm().child(t::aurora::this_session()).child(
            div().w(px(168.0)).child(
                Select::new(&state)
                    .small()
                    .accessibility_label(
                        t::aurora::session_download_limit(speed_name(session.current).as_str()).to_string(),
                    )
                    .menu_max_h(menu_height),
            ),
        )
    }
}

fn speed_state(
    id: impl Into<ElementId>,
    selected: DownloadLimit,
    session: Option<DownloadSession>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SelectState<NamedDropdown<DownloadLimit>>> {
    let mut created = false;
    let state = window.use_keyed_state(id, cx, |window, cx| {
        created = true;
        let options = speed_options()
            .map(|mut option| {
                if session.is_some_and(|active| active.saved == option.item) {
                    option.name = DropdownName::new(t::aurora::saved_download_limit(option.name.as_str()).to_string());
                }
                option
            })
            .collect();
        let mut state = SelectState::new(NamedDropdown::new(options), None, window, cx);
        state.set_selected_value(&selected, window, cx);
        state
    });
    if created {
        window
            .subscribe(&state, cx, move |_, event: &SelectEvent<_>, window, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    if let Some(session) = session {
                        cx.global::<CompetitivePreferences>().change_session(session, *value);
                    } else {
                        cx.global_mut::<CompetitivePreferences>().change(|config| config.download_limit = *value);
                    }
                    window.refresh();
                }
            })
            .detach();
    } else if state.read(cx).selected_value() != Some(&selected) {
        state.update(cx, |state, cx| state.set_selected_value(&selected, window, cx));
    }
    state
}

fn download_limit() -> SettingItemWidget {
    SettingItemWidget::Competitive(
        true,
        Rc::new(|config, window, cx| {
            let state = speed_state("gameplay-download-limit", config.download_limit, None, window, cx);
            let saved = Select::new(&state)
                .accessibility_label(t::aurora::download_limit())
                .menu_width(px(168.0))
                .disabled(!config.enabled);
            if let Some(session) = cx.global::<crate::entity::GameplayActivity>().session.filter(|_| config.enabled) {
                use gpui::prelude::*;
                gpui_component::v_flex()
                    .items_end()
                    .gap_1()
                    .child(div().w(px(168.0)).child(saved))
                    .child(SessionSpeed {
                        id: "session-download-limit".into(),
                        session,
                    })
                    .into_any_element()
            } else {
                saved.into_any_element()
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::{CompetitiveConfig, CompetitivePreferences, DownloadLimit, GameplayControl};

    #[cfg(windows)]
    #[test]
    fn repeat_checks_keep_only_two_samples_and_never_reuse_a_missing_reading() {
        use super::{ActivityCheck, ActivitySample};
        use aurora::system_activity::Activity;

        let mut view = ActivityCheck::default();
        for (time, cpu) in [("first", Some(1)), ("second", Some(3)), ("third", None)] {
            view.record(ActivitySample {
                time: time.into(),
                apps: cpu.map(|_| aurora::system_activity::apps::Reading::Measured(Vec::new())),
                activity: Activity {
                    busy_percent: cpu,
                    launcher_percent: Some(0.01),
                    content_mbps: Some(0.0),
                    network: None,
                    memory: None,
                },
            });
        }
        let previous = view.previous.unwrap();
        let latest = view.latest.unwrap();
        assert_eq!(previous.time, "second");
        assert_eq!(latest.time, "third");
        assert!(previous.apps.is_none() && latest.apps.is_none());
        assert_eq!(previous.readings()[0].as_deref(), Some("3%"));
        let readings = latest.readings();
        assert_eq!(readings[0], None);
        assert_eq!(readings[1].as_deref(), Some("<0.1%"));
        assert_eq!(readings[4], None);
        assert_eq!(readings[6].as_deref(), Some("0.00 Mbps"));
    }

    #[test]
    fn preset_edits_one_snapshot_keeps_launch_preferences_and_undo_restores_exactly() {
        let (mut receiver, backend, _, _) = bridge::handle::create_pair();
        let mut view = CompetitivePreferences::new(backend);
        let original = CompetitiveConfig {
            enabled: false,
            multiplayer_quick_play_only: true,
            quiet_launcher: false,
            defer_network: false,
            skip_live_output: true,
            prioritize_game: true,
            download_limit: DownloadLimit::Mbps5,
        };
        view.receive(original, None);
        view.toggle_preset();
        let preset = view.current().unwrap();
        assert!(preset.enabled && preset.quiet_launcher && preset.defer_network);
        assert!(preset.multiplayer_quick_play_only && preset.skip_live_output && preset.prioritize_game);
        assert_eq!(preset.download_limit, DownloadLimit::AfterPlay);
        assert!(matches!(
            receiver.try_recv(),
            Some(super::MessageToBackend::GameplayControl(GameplayControl::Save(config))) if config == preset
        ));
        assert!(receiver.try_recv().is_none());
        view.receive(preset, Some(preset));
        view.toggle_preset();
        assert_eq!(view.current(), Some(original));
        view.receive(preset, Some(original)); // Restore could not be written.
        assert_eq!(view.before_preset, Some(original));
        view.toggle_preset();
        view.receive(original, Some(original));
        assert_eq!(view.current(), Some(original));
        assert_eq!(view.before_preset, None);
    }

    #[test]
    fn preset_undo_never_overrides_manual_edits_or_failed_saves() {
        let (_receiver, backend, _, _) = bridge::handle::create_pair();
        let mut view = CompetitivePreferences::new(backend);
        let original = CompetitiveConfig::default();
        let preset = original.match_preset();
        view.receive(original, None);
        view.toggle_preset();
        view.receive(original, Some(preset));
        assert_eq!(view.before_preset, None);
        view.toggle_preset();
        view.receive(preset, Some(preset));
        view.change(|config| config.skip_live_output = true);
        assert_eq!(view.before_preset, None);
        let edited = view.current().unwrap();
        view.receive(edited, Some(edited));
        view.toggle_preset();
        assert_eq!(view.current(), Some(edited));
        view.receive(original, None);
        view.toggle_preset();
        view.receive(preset, Some(preset));
        view.receive(edited, None);
        assert_eq!(view.before_preset, None);
    }

    #[test]
    fn temporary_speeds_and_saved_edits_do_not_overwrite_each_other() {
        let (mut receiver, backend, _, _) = bridge::handle::create_pair();
        let mut view = CompetitivePreferences::new(backend);
        let saved = CompetitiveConfig {
            enabled: true,
            ..Default::default()
        };
        view.receive(saved, None);
        let session = super::DownloadSession {
            id: uuid::Uuid::nil(),
            saved: saved.download_limit,
            current: saved.download_limit,
        };
        view.change_session(session, DownloadLimit::Unlimited);
        view.change(|config| config.quiet_launcher = false);
        view.change_session(session, DownloadLimit::Kbps250);
        assert_eq!(view.current().unwrap().download_limit, saved.download_limit);
        assert!(matches!(
            receiver.try_recv(),
            Some(super::MessageToBackend::GameplayControl(GameplayControl::Save(config)))
                if !config.quiet_launcher && config.download_limit == saved.download_limit
        ));
        assert!(matches!(
            receiver.try_recv(),
            Some(super::MessageToBackend::GameplayControl(GameplayControl::SessionLimit(edit)))
                if edit.current == DownloadLimit::Kbps250 && edit.id == session.id
        ));
        assert!(receiver.try_recv().is_none());
    }

    #[test]
    fn rapid_edits_survive_stale_confirmations_and_failed_saves_restore_the_saved_value() {
        let (mut receiver, backend, _, _) = bridge::handle::create_pair();
        let mut view = CompetitivePreferences::new(backend);
        assert_eq!(view.current(), None);
        let saved = CompetitiveConfig::default();
        assert!(view.receive(saved, None));
        let enabled = CompetitiveConfig { enabled: true, ..saved };
        let slower = CompetitiveConfig {
            download_limit: DownloadLimit::Kbps250,
            ..enabled
        };
        view.change(|config| config.enabled = true);
        view.change(|config| config.download_limit = DownloadLimit::Kbps250);
        assert!(matches!(
            receiver.try_recv(),
            Some(bridge::message::MessageToBackend::GameplayControl(GameplayControl::Save(config))) if config == slower
        ));
        assert!(receiver.try_recv().is_none());
        assert!(!view.receive(enabled, Some(enabled)));
        assert!(!view.receive(enabled, None));
        assert_eq!(view.current(), Some(slower));
        assert!(!view.receive(slower, Some(slower)));
        assert_eq!(view.pending, None);
        view.change(|config| *config = saved);
        assert!(view.receive(slower, Some(saved)));
        assert_eq!(view.current(), Some(slower));
        assert!(view.receive(enabled, None));
        assert_eq!(view.current(), Some(enabled));
    }
}
