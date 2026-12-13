//! A/B Benchmark: compare Ephemera, Java worker counts and performance modes on the
//! same Quick Play target. The backend restores the instance's original mods and performance mode afterwards, and the
//! result is drawn as paired bars with B's change against A.

use std::sync::Arc;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, InstanceStatus},
    message::{
        BenchmarkComparison, BenchmarkMetricDelta, BenchmarkRequest, BenchmarkVariant, MessageToBackend,
        QuickPlayLaunch,
    },
    modal_action::ModalAction,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    dialog::Dialog,
    h_flex,
    scroll::ScrollableElement,
    spinner::Spinner,
    v_flex,
};
use schema::instance::PerformanceMode;

use crate::{
    aurora_ui::{
        components,
        tokens::{SPACE_1, SPACE_2, SPACE_3},
    },
    component::error_alert::ErrorAlert,
    entity::instance::InstanceEntry,
    readiness::push_action_error,
    root,
};

const RUN_LENGTHS: [u32; 3] = [30, 60, 120];
const LOAD_ALLOWANCES: [u32; 3] = [30, 60, 90];
const MAX_TARGET_WORLDS: usize = 5;
const BAR_HEIGHT: Rems = rems(0.875);
/// Wide enough for a configuration's Ephemera and performance-mode pickers to sit on one row.
const DIALOG_WIDTH: Pixels = px(640.0);
/// A change smaller than this is shown as neutral, since run-to-run noise is about this large.
const NOISE_PERCENT: f64 = 2.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    A,
    B,
}

struct BenchmarkModalState {
    instance_id: InstanceID,
    instance: Option<Entity<InstanceEntry>>,
    backend_handle: BackendHandle,
    config_a: BenchmarkVariant,
    config_b: BenchmarkVariant,
    run_seconds: u32,
    load_seconds: u32,
    target: Option<Arc<str>>,
    running: bool,
    result: Option<BenchmarkComparison>,
    history: Vec<BenchmarkComparison>,
    error: Option<SharedString>,
    _task: Task<()>,
    _history_task: Task<()>,
}

fn toggle_label(value: Option<bool>) -> &'static str {
    match value {
        None => t::aurora::benchmark_keep(),
        Some(true) => t::aurora::benchmark_on(),
        Some(false) => t::aurora::benchmark_off(),
    }
}

fn mode_label(value: Option<PerformanceMode>) -> &'static str {
    match value {
        None => t::aurora::benchmark_keep(),
        Some(PerformanceMode::Efficient) => t::aurora::performance_efficient(),
        Some(PerformanceMode::Balanced) => t::aurora::performance_balanced(),
        Some(PerformanceMode::Performance) => t::aurora::performance_performance(),
    }
}

/// Bar widths for two values, relative to the larger.
pub(crate) fn bar_fractions(a: f64, b: f64) -> (f32, f32) {
    let max = a.max(b);
    if !(max.is_finite() && max > 0.0) {
        return (0.0, 0.0);
    }
    let fraction = |value: f64| {
        if value.is_finite() {
            (value / max).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    };
    (fraction(a), fraction(b))
}

/// Whether B improves on A, worsens it, or stays within noise.
pub(crate) fn verdict(delta: &BenchmarkMetricDelta) -> Option<bool> {
    if delta.percent.abs() < NOISE_PERCENT {
        return None;
    }
    Some((delta.percent > 0.0) == delta.higher_is_better)
}

impl BenchmarkModalState {
    fn new(
        instance_id: InstanceID,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let instance = root::instance_entry(instance_id, cx);
        if let Some(instance) = &instance {
            cx.observe(instance, |_, _, cx| cx.notify()).detach();
        }
        let mut this = Self {
            instance_id,
            instance,
            backend_handle,
            config_a: BenchmarkVariant {
                ephemera_enabled: Some(false),
                ..Default::default()
            },
            config_b: BenchmarkVariant {
                ephemera_enabled: Some(true),
                ..Default::default()
            },
            run_seconds: 60,
            load_seconds: 60,
            target: None,
            running: false,
            result: None,
            history: Vec::new(),
            error: None,
            _task: Task::ready(()),
            _history_task: Task::ready(()),
        };
        this.load_history(window, cx);
        this
    }

    fn stopped(&self, cx: &App) -> bool {
        self.instance
            .as_ref()
            .is_some_and(|entry| entry.read(cx).status == InstanceStatus::NotRunning)
    }

    fn load_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::GetBenchmarkHistory {
            id: self.instance_id,
            channel: tx,
        });
        self._history_task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(history) = rx.await {
                _ = this.update(cx, |this, cx| {
                    if this.result.is_none() {
                        this.result = history.first().cloned();
                    }
                    this.history = history;
                    cx.notify();
                });
            }
        });
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || !self.stopped(cx) {
            return;
        }
        if self.config_a == self.config_b {
            self.error = Some(t::aurora::benchmark_same_configs().into());
            cx.notify();
            return;
        }
        self.running = true;
        self.error = None;
        cx.notify();
        let request = BenchmarkRequest {
            config_a: self.config_a,
            config_b: self.config_b,
            run_seconds: self.run_seconds,
            load_seconds: self.load_seconds,
            quick_play: self.target.as_ref().map(|world| QuickPlayLaunch::Singleplayer(world.as_ref().into())),
        };
        let modal_action = ModalAction::default();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::RunBenchmark {
            id: self.instance_id,
            request,
            modal_action: modal_action.clone(),
            channel: tx,
        });
        crate::modals::generic::show_modal(
            window,
            cx,
            t::aurora::benchmark_running().into(),
            t::aurora::benchmark_failed().into(),
            modal_action,
        );
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.running = false;
                match received {
                    Ok(Ok(comparison)) => this.result = Some(comparison),
                    Ok(Err(err)) => this.error = Some(err.to_string().into()),
                    Err(_) => push_action_error(t::aurora::launcher_no_response(), window, cx),
                }
                this.load_history(window, cx);
                cx.notify();
            });
        });
    }

    fn variant_mut(&mut self, side: Side) -> &mut BenchmarkVariant {
        match side {
            Side::A => &mut self.config_a,
            Side::B => &mut self.config_b,
        }
    }

    fn variant_picker(&self, side: Side, cx: &mut Context<Self>) -> impl IntoElement {
        let variant = match side {
            Side::A => self.config_a,
            Side::B => self.config_b,
        };
        let name = match side {
            Side::A => "A",
            Side::B => "B",
        };
        let toggle = |key: &str, selected: Option<bool>, set: fn(&mut BenchmarkVariant, Option<bool>)| {
            let mut strip = components::tab_strip(cx);
            for value in [None, Some(true), Some(false)] {
                let id = SharedString::from(format!("benchmark-{name}-{key}-{value:?}"));
                strip = strip.child(components::tab(id, toggle_label(value), selected == value, cx).on_click(
                    cx.listener(move |this, _, _, cx| {
                        set(this.variant_mut(side), value);
                        cx.notify();
                    }),
                ));
            }
            strip
        };
        let ephemera = toggle("ephemera", variant.ephemera_enabled, |v, value| v.ephemera_enabled = value);
        let workers = toggle("workers", variant.reduce_java_workers, |v, value| v.reduce_java_workers = value);
        let mut mode = components::tab_strip(cx);
        let modes = [
            None,
            Some(PerformanceMode::Efficient),
            Some(PerformanceMode::Balanced),
            Some(PerformanceMode::Performance),
        ];
        for value in modes {
            let id = SharedString::from(format!("benchmark-{name}-mode-{value:?}"));
            mode = mode.child(components::tab(id, mode_label(value), variant.performance_mode == value, cx).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.variant_mut(side).performance_mode = value;
                    cx.notify();
                }),
            ));
        }
        let muted = cx.theme().muted_foreground;
        // Wrap controls on narrow windows.
        v_flex()
            .gap(SPACE_2)
            .child(div().font_weight(FontWeight::SEMIBOLD).child(t::aurora::benchmark_config(name)))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_start()
                    .gap(SPACE_3)
                    .child(
                        v_flex()
                            .gap(SPACE_1)
                            .child(div().text_xs().text_color(muted).child("Ephemera"))
                            .child(ephemera),
                    )
                    .child(
                        v_flex()
                            .gap(SPACE_1)
                            .child(div().text_xs().text_color(muted).child(t::aurora::benchmark_mode()))
                            .child(mode),
                    )
                    .child(
                        v_flex()
                            .gap(SPACE_1)
                            .child(div().text_xs().text_color(muted).child(t::aurora::reduce_java_workers()))
                            .child(workers),
                    ),
            )
    }

    fn seconds_picker(
        &self,
        id: &'static str,
        values: [u32; 3],
        current: u32,
        set: fn(&mut Self, u32),
        cx: &mut Context<Self>,
    ) -> Div {
        let mut strip = components::tab_strip(cx);
        for value in values {
            strip = strip.child(
                components::tab(SharedString::from(format!("{id}-{value}")), format!("{value}s"), value == current, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        set(this, value);
                        cx.notify();
                    })),
            );
        }
        strip
    }

    fn target_picker(&self, cx: &mut Context<Self>) -> Div {
        let mut strip = components::tab_strip(cx).flex_wrap().h_auto();
        strip = strip.child(
            components::tab("benchmark-target-menu", t::aurora::benchmark_target_menu(), self.target.is_none(), cx)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.target = None;
                    cx.notify();
                })),
        );
        let worlds = self.instance.as_ref().and_then(|entry| entry.read(cx).worlds.read(cx).clone());
        for (index, world) in worlds.iter().flat_map(|worlds| worlds.iter()).take(MAX_TARGET_WORLDS).enumerate() {
            let Some(level) = world.level_path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let level: Arc<str> = Arc::from(level);
            let selected = self.target.as_deref() == Some(&*level);
            strip = strip.child(
                components::tab(("benchmark-target-world", index), world.title.to_string(), selected, cx).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.target = Some(level.clone());
                        cx.notify();
                    }),
                ),
            );
        }
        strip
    }

    fn metric_bars(
        label: &'static str,
        unit: &'static str,
        delta: &BenchmarkMetricDelta,
        cx: &App,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (fraction_a, fraction_b) = bar_fractions(delta.a, delta.b);
        let color = match verdict(delta) {
            Some(true) => theme.success,
            Some(false) => theme.danger,
            None => muted,
        };
        let bar = |side: &'static str, fraction: f32, value: f64, fill: Hsla| {
            h_flex()
                .gap(SPACE_2)
                .items_center()
                .child(div().w(rems(1.0)).text_xs().text_color(muted).child(side))
                .child(
                    components::well(cx)
                        .flex_1()
                        .h(BAR_HEIGHT)
                        .child(div().h_full().w(relative(fraction)).bg(fill)),
                )
                .child(div().w(rems(5.5)).text_xs().text_right().child(format!("{value:.1} {unit}")))
        };
        v_flex()
            .gap(SPACE_1)
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(label))
                    .child(div().text_sm().text_color(color).child(format!("{:+.1}%", delta.percent))),
            )
            .child(bar("A", fraction_a, delta.a, muted.opacity(0.6)))
            .child(bar("B", fraction_b, delta.b, theme.primary))
    }

    fn result_panel(&self, result: &BenchmarkComparison, cx: &App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut panel = components::well(cx)
            .flex()
            .flex_col()
            .p(SPACE_3)
            .gap(SPACE_3)
            .child(
                v_flex()
                    .gap(SPACE_1)
                    .child(div().text_sm().child(format!("A: {}   B: {}", result.label_a, result.label_b)))
                    .child(div().text_xs().text_color(muted).child(t::aurora::benchmark_result_facts(
                        &format_timestamp(result.created_at_ms),
                        result.run_seconds,
                        result.target.as_deref().unwrap_or(t::aurora::benchmark_target_menu()),
                    ))),
            )
            .child(Self::metric_bars(t::aurora::benchmark_avg_fps(), "fps", &result.avg_fps, cx))
            .child(Self::metric_bars(t::aurora::benchmark_low_fps(), "fps", &result.one_percent_low_fps, cx))
            .child(Self::metric_bars(t::aurora::benchmark_p99(), "ms", &result.p99_frame_ms, cx));
        if let Some(gc) = &result.gc_pause_ms {
            panel = panel.child(Self::metric_bars(t::aurora::benchmark_gc(), "ms", gc, cx));
        }
        if result.metrics_a.from_game_log || result.metrics_b.from_game_log {
            panel = panel.child(div().text_xs().text_color(muted).child(t::aurora::benchmark_from_log()));
        }
        panel
    }

    fn render(&mut self, modal: Dialog, _window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let muted = cx.theme().muted_foreground;
        let stopped = self.stopped(cx);
        let worker_issue = self.instance.as_ref().and_then(|instance| {
            let configuration = &instance.read(cx).configuration;
            let choices = aurora::benchmark::worker_choices(
                [self.config_a.reduce_java_workers, self.config_b.reduce_java_workers],
                configuration.reduce_java_workers,
            );
            if !choices.contains(&Some(true)) {
                return None;
            }
            let manual = configuration
                .jvm_flags
                .as_ref()
                .is_some_and(|flags| flags.enabled && aurora::performance::custom_worker_options(&flags.flags));
            cx.global::<crate::entity::JavaLaunchDefaults>().worker_count(manual).err()
        });
        if let Some(entry) = &self.instance {
            let entry = entry.read(cx);
            entry.worlds_state.set_observed();
            if entry.worlds_state.should_load() {
                self.backend_handle.send(MessageToBackend::RequestLoadWorlds { id: self.instance_id });
            }
        }

        let presets = h_flex()
            .flex_wrap()
            .gap(SPACE_2)
            .child(
                Button::new("benchmark-preset-ephemera")
                    .small()
                    .compact()
                    .label(t::aurora::benchmark_preset_ephemera())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.config_a = BenchmarkVariant {
                            ephemera_enabled: Some(false),
                            ..Default::default()
                        };
                        this.config_b = BenchmarkVariant {
                            ephemera_enabled: Some(true),
                            ..Default::default()
                        };
                        cx.notify();
                    })),
            )
            .child(
                Button::new("benchmark-preset-gc")
                    .small()
                    .compact()
                    .label(t::aurora::benchmark_preset_gc())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.config_a = BenchmarkVariant {
                            performance_mode: Some(PerformanceMode::Balanced),
                            ..Default::default()
                        };
                        this.config_b = BenchmarkVariant {
                            performance_mode: Some(PerformanceMode::Performance),
                            ..Default::default()
                        };
                        cx.notify();
                    })),
            )
            .child(
                Button::new("benchmark-preset-workers")
                    .small()
                    .compact()
                    .label(t::aurora::benchmark_preset_workers())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.config_a = BenchmarkVariant {
                            reduce_java_workers: Some(false),
                            ..Default::default()
                        };
                        this.config_b = BenchmarkVariant {
                            reduce_java_workers: Some(true),
                            ..Default::default()
                        };
                        cx.notify();
                    })),
            );

        let mut body = v_flex()
            .id("benchmark-body")
            .gap(SPACE_3)
            .max_h(rems(36.0))
            .overflow_y_scrollbar()
            .child(div().text_xs().text_color(muted).child(t::aurora::benchmark_desc()))
            .child(presets)
            .child(self.variant_picker(Side::A, cx))
            .child(self.variant_picker(Side::B, cx))
            .when_some(worker_issue, |body, reason| body.child(div().text_sm().text_color(muted).child(reason)))
            .child(div().text_xs().text_color(muted).child(t::aurora::benchmark_target()))
            .child(self.target_picker(cx))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(SPACE_3)
                    .child(
                        v_flex()
                            .gap(SPACE_1)
                            .child(div().text_xs().text_color(muted).child(t::aurora::benchmark_load()))
                            .child(self.seconds_picker(
                                "benchmark-load",
                                LOAD_ALLOWANCES,
                                self.load_seconds,
                                |this, value| this.load_seconds = value,
                                cx,
                            )),
                    )
                    .child(
                        v_flex()
                            .gap(SPACE_1)
                            .child(div().text_xs().text_color(muted).child(t::aurora::benchmark_length()))
                            .child(self.seconds_picker(
                                "benchmark-length",
                                RUN_LENGTHS,
                                self.run_seconds,
                                |this, value| this.run_seconds = value,
                                cx,
                            )),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(t::aurora::benchmark_restore_note()));
        if !stopped {
            body = body.child(div().text_sm().text_color(muted).child(t::aurora::benchmark_close_first()));
        }
        if let Some(error) = &self.error {
            body = body.child(ErrorAlert::new(t::aurora::benchmark_failed().into(), error.clone()));
        }
        if self.running {
            body = body.child(
                h_flex()
                    .gap(SPACE_2)
                    .items_center()
                    .child(Spinner::new().small())
                    .child(div().text_sm().text_color(muted).child(t::aurora::benchmark_running())),
            );
        }
        if let Some(result) = &self.result {
            body = body
                .child(components::section_title(t::aurora::benchmark_result(), cx))
                .child(self.result_panel(result, cx));
        }
        if self.history.len() > 1 {
            body = body.child(components::section_title(t::aurora::benchmark_history(), cx));
            let mut list = v_flex().gap(SPACE_1);
            for (index, record) in self.history.iter().enumerate() {
                let selected = self.result.as_ref().is_some_and(|result| result.id == record.id);
                let record_for_click = record.clone();
                list = list.child(
                    components::selectable(selected, cx)
                        .id(("benchmark-history", index))
                        .flex()
                        .gap(SPACE_2)
                        .px(SPACE_2)
                        .py(SPACE_1)
                        .text_xs()
                        .cursor_pointer()
                        .child(div().flex_none().text_color(muted).child(format_timestamp(record.created_at_ms)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{} vs {}", record.label_a, record.label_b)),
                        )
                        .child(div().flex_none().child(format!("{:+.1}% fps", record.avg_fps.percent)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.result = Some(record_for_click.clone());
                            cx.notify();
                        })),
                );
            }
            body = body.child(list);
        }

        modal
            .overlay_closable(!self.running)
            .keyboard(!self.running)
            .close_button(!self.running)
            .title(t::aurora::benchmark_title())
            .width(DIALOG_WIDTH)
            .child(body)
            .footer(
                h_flex()
                    .w_full()
                    .gap(SPACE_2)
                    .justify_end()
                    .child(
                        Button::new("close_benchmark")
                            .label(t::aurora::bisect_close())
                            .disabled(self.running)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("run_benchmark")
                            .primary()
                            .label(t::aurora::benchmark_run())
                            .disabled(self.running || !stopped || worker_issue.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.run(window, cx))),
                    ),
            )
    }
}

fn format_timestamp(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "Unknown time".to_owned())
}

/// Opens the A/B Benchmark dialog for an instance.
pub fn open_benchmark_modal(instance_id: InstanceID, backend_handle: BackendHandle, window: &mut Window, cx: &mut App) {
    let state = cx.new(|cx| BenchmarkModalState::new(instance_id, backend_handle, window, cx));
    window.open_dialog(cx, move |modal, window, cx| {
        cx.update_entity(&state, |state, cx| state.render(modal, window, cx))
    });
}

#[cfg(test)]
mod tests {
    use bridge::message::BenchmarkMetricDelta;

    use super::{bar_fractions, verdict};

    #[test]
    fn bars_scale_to_the_larger_value_and_verdicts_respect_direction() {
        assert_eq!(bar_fractions(50.0, 100.0), (0.5, 1.0));
        assert_eq!(bar_fractions(0.0, 0.0), (0.0, 0.0));
        assert_eq!(bar_fractions(f64::NAN, 1.0), (0.0, 1.0));
        let delta = |percent: f64, higher_is_better| BenchmarkMetricDelta {
            a: 1.0,
            b: 1.0,
            percent,
            higher_is_better,
        };
        assert_eq!(verdict(&delta(10.0, true)), Some(true));
        assert_eq!(verdict(&delta(10.0, false)), Some(false));
        assert_eq!(verdict(&delta(-10.0, false)), Some(true));
        assert_eq!(verdict(&delta(1.0, true)), None);
    }
}
