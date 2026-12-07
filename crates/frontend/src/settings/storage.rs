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
        tokens::{SPACE_1, SPACE_2, SPACE_3},
    },
    entity::DataEntities,
    icon::PandoraIcon,
    settings::{SettingGroup, SettingItem, SettingItemWidget, SettingPage},
};

pub(super) fn create_page(data: &DataEntities, window: &mut Window, cx: &mut App) -> SettingPage {
    let view = cx.new(|cx| StorageManagerView::new(data.backend_handle.clone(), window, cx));

    SettingPage {
        title: t::aurora::storage_title,
        groups: vec![SettingGroup {
            title: Some(t::aurora::storage_overview),
            items: vec![SettingItem {
                title: t::aurora::storage_overview,
                description: t::aurora::storage_overview_desc,
                widget: SettingItemWidget::Any(Rc::new(move |_, _| view.clone().into_any_element())),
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
    _task: Task<()>,
}

impl StorageManagerView {
    fn new(backend_handle: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            backend_handle,
            overview: None,
            busy: false,
            _task: Task::ready(()),
        };
        this.refresh(window, cx);
        this
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::GetStorageOverview { channel: tx });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let Ok(overview) = rx.await else {
                return;
            };
            let _ = this.update_in(cx, |this, _, cx| {
                this.overview = Some(overview);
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
                        this.refresh(window, cx);
                    },
                    Ok(Err(err)) => {
                        let note: Notification =
                            (NotificationType::Warning, SharedString::from(err.to_string())).into();
                        window.push_notification(note.autohide(true), cx);
                        cx.notify();
                    },
                    Err(_) => cx.notify(),
                }
            });
        });
    }
}

impl Render for StorageManagerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy;

        let Some(overview) = &self.overview else {
            return h_flex()
                .gap(SPACE_2)
                .items_center()
                .py(SPACE_2)
                .child(Spinner::new().small())
                .into_any_element();
        };

        let header = h_flex()
            .w_full()
            .gap(SPACE_2)
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_xs().text_color(muted).child(t::aurora::storage_total()))
                    .child(div().text_xl().font_weight(FontWeight::BOLD).child(format_size(overview.total_bytes))),
            )
            .child(
                Button::new("storage-refresh")
                    .small()
                    .compact()
                    .icon(PandoraIcon::RefreshCcw)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            );

        let cache_rows = components::well(cx)
            .flex()
            .flex_col()
            .w_full()
            .p(SPACE_2)
            .gap(SPACE_2)
            .child(stat_row(t::aurora::storage_instances(), overview.instances_bytes, None, muted))
            .child(components::groove())
            .child(stat_row(t::aurora::storage_shared_game(), overview.shared_game_bytes, None, muted))
            .child(components::groove())
            .child(stat_row(
                t::aurora::storage_temp(),
                overview.temp_bytes,
                Some(
                    Button::new("prune-temp")
                        .small()
                        .compact()
                        .label(t::aurora::storage_clean_temp())
                        .disabled(busy || overview.temp_bytes == 0)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.prune(
                                StoragePruneOptions {
                                    prune_temp: true,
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
                t::aurora::storage_metadata_cache(),
                overview.metadata_cache_bytes,
                Some(
                    Button::new("prune-metadata")
                        .small()
                        .compact()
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
                overview.aurora_jar_cache_bytes,
                Some(
                    Button::new("prune-aurora-cache")
                        .small()
                        .compact()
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
                        .child(div().text_xs().text_color(muted).child(format_size(rt.size_bytes)))
                        .child(
                            Button::new(("remove-runtime", idx))
                                .small()
                                .compact()
                                .danger()
                                .label(t::aurora::storage_remove_runtime())
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.prune(
                                        StoragePruneOptions {
                                            remove_runtimes: vec![rt_name.clone()],
                                            ..Default::default()
                                        },
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                );
            }
        }

        let mut root = v_flex().w(px(520.0)).max_w_full().gap(SPACE_3).child(header).child(cache_rows).child(
            v_flex()
                .gap(SPACE_1)
                .child(
                    h_flex()
                        .justify_between()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(t::aurora::storage_runtimes())
                        .child(format_size(overview.runtimes_bytes)),
                )
                .child(runtimes_box),
        );

        if !overview.instances.is_empty() {
            let mut inst_box = components::well(cx).flex().flex_col().w_full().p(SPACE_2).gap(SPACE_2);
            for (idx, inst) in overview.instances.iter().enumerate() {
                if idx > 0 {
                    inst_box = inst_box.child(components::groove());
                }
                let breakdown = format!(
                    "Mods {} · Worlds {} · Backups {} · Logs {}",
                    format_size(inst.mods_bytes),
                    format_size(inst.saves_bytes),
                    format_size(inst.backups_bytes),
                    format_size(inst.logs_bytes),
                );
                inst_box = inst_box.child(
                    v_flex()
                        .gap(SPACE_1)
                        .child(
                            h_flex()
                                .justify_between()
                                .gap(SPACE_2)
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(inst.name.to_string()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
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
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(t::aurora::storage_instances()),
                    )
                    .child(inst_box),
            );
        }

        root.into_any_element()
    }
}

fn stat_row(label: &'static str, bytes: u64, action: Option<AnyElement>, muted: Hsla) -> AnyElement {
    h_flex()
        .w_full()
        .gap(SPACE_2)
        .items_center()
        .child(div().flex_1().text_sm().child(label))
        .child(div().text_xs().text_color(muted).child(format_size(bytes)))
        .when_some(action, |this, btn| this.child(btn))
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
