use std::{rc::Rc, sync::Arc};

use bridge::{
    handle::BackendHandle,
    message::{MessageToBackend, StorageOverview, StoragePruneOptions},
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    notification::{Notification, NotificationType},
    spinner::Spinner,
    v_flex,
};

use crate::{
    aurora_ui::{
        components,
        tokens::{CONTROL_SM, SPACE_1, SPACE_2, SPACE_3, SPACE_6},
    },
    entity::DataEntities,
    icon::PandoraIcon,
    settings::{SettingGroup, SettingItem, SettingItemWidget, SettingPage},
};

pub(super) fn create_page(data: &DataEntities, cx: &mut App) -> SettingPage {
    let view = cx.new(|_| StorageManagerView::new(data.backend_handle.clone()));

    SettingPage {
        id: "storage",
        title: t::aurora::storage_title,
        symbol: "hard_drive",
        groups: vec![SettingGroup {
            title: Some(t::aurora::storage_overview),
            items: vec![SettingItem {
                title: t::aurora::storage_overview,
                description: t::aurora::storage_overview_desc,
                widget: SettingItemWidget::FullWidth(Rc::new(move |_, _| view.clone().into_any_element())),
                ..Default::default()
            }]
            .into(),
            searched_items: None,
        }]
        .into(),
        searched_groups: None,
    }
}

struct StorageManagerView {
    backend_handle: BackendHandle,
    overview: Option<StorageOverview>,
    busy: bool,
    load_failed: bool,
    _task: Task<()>,
}

impl StorageManagerView {
    fn new(backend_handle: BackendHandle) -> Self {
        Self {
            backend_handle,
            overview: None,
            busy: false,
            load_failed: false,
            _task: Task::ready(()),
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::GetStorageOverview { channel: tx });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let result = rx.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.overview = result.ok();
                this.load_failed = this.overview.is_none();
                this.busy = false;
                cx.notify();
            });
        });
    }

    fn prune(&mut self, options: StoragePruneOptions, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::PruneStorage { options, channel: tx });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match received {
                    Ok(Ok(report)) => {
                        let msg =
                            if report.reclaimed_bytes > 0 || report.removed_files > 0 || report.removed_runtimes > 0 {
                                t::aurora::storage_reclaimed_toast(&format_size(report.reclaimed_bytes))
                            } else {
                                t::aurora::storage_nothing_to_clean().to_owned()
                            };
                        let note: Notification = (NotificationType::Success, SharedString::from(msg)).into();
                        window.push_notification(note.autohide(true), cx);
                    },
                    Ok(Err(err)) => {
                        let note: Notification =
                            (NotificationType::Warning, SharedString::from(err.to_string())).into();
                        window.push_notification(note.autohide(true), cx);
                    },
                    Err(_) => {
                        let note: Notification =
                            (NotificationType::Warning, SharedString::from(t::aurora::settings_request_failed()))
                                .into();
                        window.push_notification(note.autohide(true), cx);
                    },
                }
                // A cleanup can remove some files before it reports an error.
                this.refresh(window, cx);
            });
        });
    }
}

impl Render for StorageManagerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.overview.is_none() && !self.busy && !self.load_failed {
            self.refresh(window, cx);
        }
        let muted = cx.theme().muted_foreground;
        let busy = self.busy;

        let refresh = Button::new("storage-refresh")
            .small()
            .compact()
            .icon(PandoraIcon::RefreshCcw)
            .label(t::aurora::storage_refresh())
            .disabled(busy)
            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx)));
        let Some(overview) = &self.overview else {
            return h_flex()
                .gap(SPACE_2)
                .py(SPACE_2)
                .when_else(
                    busy,
                    |row| row.child(Spinner::new().small()),
                    |row| row.child(t::aurora::settings_request_failed()).child(refresh),
                )
                .into_any_element();
        };

        let total = overview.total_bytes.max(1) as f32;
        let instances_share = (overview.instances_bytes as f32 / total).clamp(0.0, 1.0);
        let shared_share = (overview.shared_game_bytes as f32 / total).clamp(0.0, 1.0);
        let cache_bytes = overview.temp_bytes + overview.metadata_cache_bytes + overview.aurora_jar_cache_bytes;
        let cache_share = (cache_bytes as f32 / total).clamp(0.0, 1.0);
        let primary = cx.theme().primary;
        let success = cx.theme().success;
        let warning = cx.theme().warning;
        let usage_bar = components::well(cx)
            .flex()
            .w_full()
            .h(SPACE_2)
            .overflow_hidden()
            .when(instances_share > 0.002, |bar| bar.child(div().h_full().w(relative(instances_share)).bg(primary)))
            .when(shared_share > 0.002, |bar| bar.child(div().h_full().w(relative(shared_share)).bg(success)))
            .when(cache_share > 0.002, |bar| bar.child(div().h_full().w(relative(cache_share)).bg(warning)));
        let legend_item = |color: Hsla, label: &'static str| {
            h_flex()
                .gap(SPACE_1)
                .items_center()
                .child(div().size(SPACE_2).flex_none().bg(color))
                .child(label)
        };
        let usage_legend = h_flex()
            .flex_wrap()
            .gap(SPACE_3)
            .text_xs()
            .text_color(muted)
            .child(legend_item(primary, t::aurora::storage_instances()))
            .child(legend_item(success, t::aurora::storage_shared_game()))
            .child(legend_item(warning, t::aurora::storage_legend_caches()));

        // Refresh sits cleanly aligned on the header row beside the total figure.
        let header = v_flex()
            .w_full()
            .gap(SPACE_2)
            .child(
                h_flex()
                    .w_full()
                    .gap(SPACE_2)
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .child(div().text_xs().text_color(muted).child(t::aurora::storage_total()))
                            .child(div().text_3xl().font_weight(FontWeight::SEMIBOLD).child(format_size(overview.total_bytes))),
                    )
                    .when(busy, |row| row.child(Spinner::new().small()))
                    .child(refresh),
            )
            .child(usage_bar)
            .child(usage_legend);

        let cache_rows = components::well(cx)
            .flex()
            .flex_col()
            .w_full()
            .p(SPACE_2)
            .gap(SPACE_2)
            .child(stat_row(t::aurora::storage_instances(), Some(primary), overview.instances_bytes, None, muted))
            .child(components::groove())
            .child(stat_row(t::aurora::storage_shared_game(), Some(success), overview.shared_game_bytes, None, muted))
            .child(components::groove())
            .child(stat_row(
                t::aurora::storage_temp(),
                Some(warning),
                overview.temp_bytes,
                Some(
                    Button::new("prune-temp")
                        .small()
                        .compact()
                        .w_full()
                        .label(t::aurora::storage_clean_temp())
                        .disabled(busy || overview.temp_bytes == 0)
                        .on_click({
                            let entity = cx.entity().downgrade();
                            let size = format_size(overview.temp_bytes);
                            move |_, window, cx| {
                                let entity = entity.clone();
                                crate::modals::add_aurora::confirm_action(
                                    t::aurora::storage_clean_temp_confirm_title(),
                                    t::aurora::storage_clean_temp_confirm_body(&size),
                                    t::aurora::storage_clean_temp(),
                                    move |window, cx| {
                                        let _ = entity.update(cx, |this, cx| {
                                            this.prune(
                                                StoragePruneOptions {
                                                    prune_temp: true,
                                                    ..Default::default()
                                                },
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                    window,
                                    cx,
                                );
                            }
                        })
                        .into_any_element(),
                ),
                muted,
            ))
            .child(components::groove())
            .child(stat_row(
                t::aurora::storage_metadata_cache(),
                Some(warning),
                overview.metadata_cache_bytes,
                Some(
                    Button::new("prune-metadata")
                        .small()
                        .compact()
                        .w_full()
                        .label(t::aurora::storage_clear_metadata())
                        .disabled(busy || overview.metadata_cache_bytes == 0)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.prune(
                                StoragePruneOptions {
                                    prune_metadata_cache: true,
                                    ..Default::default()
                                },
                                window,
                                cx,
                            );
                        }))
                        .into_any_element(),
                ),
                muted,
            ))
            .child(components::groove())
            .child(stat_row(
                t::aurora::storage_aurora_cache(),
                Some(warning),
                overview.aurora_jar_cache_bytes,
                Some(
                    Button::new("prune-aurora-cache")
                        .small()
                        .compact()
                        .w_full()
                        .label(t::aurora::storage_prune_aurora())
                        .disabled(busy || overview.aurora_jar_cache_bytes == 0)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.prune(
                                StoragePruneOptions {
                                    prune_aurora_jar_cache: true,
                                    ..Default::default()
                                },
                                window,
                                cx,
                            );
                        }))
                        .into_any_element(),
                ),
                muted,
            ));

        let mut runtimes_box = components::well(cx).flex().flex_col().w_full().p(SPACE_2).gap(SPACE_2);
        if overview.runtimes.is_empty() {
            runtimes_box =
                runtimes_box.child(div().text_xs().text_color(muted).child(t::aurora::storage_no_runtimes()));
        } else {
            for (idx, rt) in overview.runtimes.iter().enumerate() {
                if idx > 0 {
                    runtimes_box = runtimes_box.child(components::groove());
                }
                let rt_name: Arc<str> = rt.name.clone();
                runtimes_box = runtimes_box.child(
                    h_flex()
                        .w_full()
                        .gap(SPACE_2)
                        .items_center()
                        .child(div().flex_1().text_sm().truncate().child(rt.name.to_string()))
                        .child(div().w(SIZE_COLUMN).text_right().text_sm().text_color(muted).child(format_size(rt.size_bytes)))
                        .child(
                            Button::new(("remove-runtime", idx))
                                .w(ACTION_COLUMN)
                                .small()
                                .compact()
                                .danger()
                                .label(t::aurora::storage_remove_runtime())
                                .disabled(busy)
                                .on_click({
                                    let entity = cx.entity().downgrade();
                                    let rt_size = format_size(rt.size_bytes);
                                    move |_, window, cx| {
                                        let entity = entity.clone();
                                        let rt_name = rt_name.clone();
                                        crate::modals::add_aurora::confirm_action(
                                            t::aurora::storage_remove_runtime_confirm_title(),
                                            t::aurora::storage_remove_runtime_confirm_body(&rt_name, &rt_size),
                                            t::aurora::storage_remove_runtime(),
                                            move |window, cx| {
                                                let rt_name = rt_name.clone();
                                                let _ = entity.update(cx, |this, cx| {
                                                    this.prune(
                                                        StoragePruneOptions {
                                                            remove_runtimes: vec![rt_name],
                                                            ..Default::default()
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                            window,
                                            cx,
                                        );
                                    }
                                }),
                        ),
                );
            }
        }

        let mut root = v_flex().w_full().pb(SPACE_6).gap(SPACE_3).child(header).child(cache_rows).child(
            v_flex()
                .gap(SPACE_1)
                .child(
                    h_flex()
                        .gap(SPACE_3)
                        .pt(SPACE_2)
                        .pr(SPACE_2)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(div().flex_1().child(t::aurora::storage_runtimes()))
                        .child(div().w(SIZE_COLUMN).text_right().text_sm().child(format_size(overview.runtimes_bytes))),
                )
                .child(runtimes_box),
        );

        if !overview.instances.is_empty() {
            let mut inst_box = components::well(cx).flex().flex_col().w_full().p(SPACE_2).gap(SPACE_2);
            for (idx, inst) in overview.instances.iter().enumerate() {
                if idx > 0 {
                    inst_box = inst_box.child(components::groove());
                }
                let accounted = inst.mods_bytes.saturating_add(inst.saves_bytes).saturating_add(inst.backups_bytes).saturating_add(inst.logs_bytes);
                let other_bytes = inst.total_bytes.saturating_sub(accounted);
                let breakdown = if other_bytes > 0 {
                    format!(
                        "Mods {} · Worlds {} · Backups {} · Logs {} · {} {}",
                        format_size(inst.mods_bytes),
                        format_size(inst.saves_bytes),
                        format_size(inst.backups_bytes),
                        format_size(inst.logs_bytes),
                        t::aurora::storage_other(),
                        format_size(other_bytes),
                    )
                } else {
                    format!(
                        "Mods {} · Worlds {} · Backups {} · Logs {}",
                        format_size(inst.mods_bytes),
                        format_size(inst.saves_bytes),
                        format_size(inst.backups_bytes),
                        format_size(inst.logs_bytes),
                    )
                };
                inst_box = inst_box.child(
                    v_flex()
                        .gap(SPACE_1)
                        .child(
                            h_flex()
                                .gap(SPACE_3)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(inst.name.to_string()),
                                )
                                .child(
                                    div()
                                        .w(SIZE_COLUMN)
                                        .text_right()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(format_size(inst.total_bytes)),
                                ),
                        )
                        .child(div().text_xs().text_color(muted).child(breakdown)),
                );
            }
            root = root.child(
                v_flex()
                    .gap(SPACE_1)
                    .child(
                        div()
                            .pt(SPACE_2)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t::aurora::storage_by_instance()),
                    )
                    .child(inst_box),
            );
        }

        root.into_any_element()
    }
}

/// Width of the size column, so figures line up down the list.
const SIZE_COLUMN: Rems = rems(6.0);
/// Width of the action column; rows without an action keep the space.
const ACTION_COLUMN: Rems = rems(7.5);

fn stat_row(label: &'static str, swatch: Option<Hsla>, bytes: u64, action: Option<AnyElement>, muted: Hsla) -> AnyElement {
    h_flex()
        .w_full()
        .min_h(CONTROL_SM)
        .gap(SPACE_3)
        .items_center()
        .child(
            h_flex()
                .flex_1()
                .gap(SPACE_2)
                .items_center()
                .text_sm()
                .when_some(swatch, |row, color| row.child(div().size(SPACE_2).flex_none().bg(color)))
                .child(label),
        )
        .child(div().w(SIZE_COLUMN).text_right().text_sm().text_color(muted).child(format_size(bytes)))
        .child(h_flex().w(ACTION_COLUMN).flex_none().justify_end().children(action))
        .into_any_element()
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}
