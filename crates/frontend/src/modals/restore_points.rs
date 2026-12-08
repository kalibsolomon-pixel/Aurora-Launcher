//! Restore points: a timeline of snapshots of an instance's `mods/` and `config/`, a preview of what restoring one
//! would change, and an explicit, confirmed restore. Worlds are never part of a restore point.

use std::sync::Arc;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, InstanceStatus},
    message::{MessageToBackend, RestorePointDiff, RestorePointReason, RestorePointSummary},
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    dialog::Dialog,
    h_flex,
    input::{Input, InputState},
    notification::{Notification, NotificationType},
    scroll::ScrollableElement,
    spinner::Spinner,
    v_flex,
};

use crate::{
    aurora_ui::{
        components,
        tokens::{SPACE_1, SPACE_2, SPACE_3},
    },
    component::error_alert::ErrorAlert,
    entity::instance::InstanceEntry,
    icon::PandoraIcon,
    readiness::push_action_error,
    root,
};

const TIMELINE_HEIGHT: Rems = rems(20.0);
const PREVIEW_PATHS: usize = 12;

enum Pending {
    Restore(RestorePointSummary),
    Delete(RestorePointSummary),
}

struct RestorePointsModalState {
    instance_id: InstanceID,
    instance: Option<Entity<InstanceEntry>>,
    backend_handle: BackendHandle,
    label_input: Entity<InputState>,
    points: Option<Vec<RestorePointSummary>>,
    preview: Option<(Arc<str>, Option<RestorePointDiff>)>,
    busy_message: Option<SharedString>,
    error: Option<SharedString>,
    pending: Option<Pending>,
    _task: Task<()>,
    _preview_task: Task<()>,
}

pub(crate) fn reason_label(reason: RestorePointReason) -> &'static str {
    match reason {
        RestorePointReason::Manual => t::aurora::restore_points_reason_manual(),
        RestorePointReason::BeforeAuroraUpdate => t::aurora::restore_points_reason_update(),
        RestorePointReason::BeforeModBisect => t::aurora::restore_points_reason_bisect(),
        RestorePointReason::BeforeRestore => t::aurora::restore_points_reason_restore(),
    }
}

fn point_title(point: &RestorePointSummary) -> String {
    match &point.label {
        Some(label) => format!("{} \u{b7} {label}", reason_label(point.reason)),
        None => reason_label(point.reason).to_owned(),
    }
}

fn delta_text(diff: &RestorePointDiff) -> String {
    format!("+{}  \u{2212}{}  ~{}", diff.added.len(), diff.removed.len(), diff.changed.len())
}

fn format_timestamp(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "Unknown time".to_owned())
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

impl RestorePointsModalState {
    fn new(
        instance_id: InstanceID,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let label_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t::aurora::restore_points_label_placeholder())
                .clean_on_escape()
        });
        let instance = root::instance_entry(instance_id, cx);
        if let Some(instance) = &instance {
            cx.observe(instance, |_, _, cx| cx.notify()).detach();
        }
        let mut this = Self {
            instance_id,
            instance,
            backend_handle,
            label_input,
            points: None,
            preview: None,
            busy_message: None,
            error: None,
            pending: None,
            _task: Task::ready(()),
            _preview_task: Task::ready(()),
        };
        this.refresh(window, cx);
        this
    }

    fn stopped(&self, cx: &App) -> bool {
        self.instance
            .as_ref()
            .is_some_and(|entry| entry.read(cx).status == InstanceStatus::NotRunning)
    }

    fn fail(&mut self, message: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        let message = message.into();
        self.busy_message = None;
        self.error = Some(message.clone());
        push_action_error(message, window, cx);
        cx.notify();
    }

    fn notify_success(message: String, window: &mut Window, cx: &mut App) {
        let note: Notification = (NotificationType::Success, SharedString::from(message)).into();
        window.push_notification(note.autohide(true), cx);
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::ListRestorePoints {
            id: self.instance_id,
            channel: tx,
        });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy_message = None;
                match received {
                    Ok(Ok(points)) => this.points = Some(points),
                    Ok(Err(err)) => this.fail(err.to_string(), window, cx),
                    Err(_) => this.fail(t::aurora::launcher_no_response(), window, cx),
                }
                cx.notify();
            });
        });
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy_message.is_some() || !self.stopped(cx) {
            return;
        }
        let raw = self.label_input.read(cx).value().trim().to_owned();
        let label = (!raw.is_empty()).then(|| Arc::<str>::from(raw));
        self.error = None;
        self.pending = None;
        self.busy_message = Some(t::aurora::restore_points_creating().into());
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::CreateRestorePoint {
            id: self.instance_id,
            label,
            channel: tx,
        });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| match received {
                Ok(Ok(point)) => {
                    this.label_input.update(cx, |input, cx| input.set_value("", window, cx));
                    Self::notify_success(t::aurora::restore_points_created_toast(point.file_count), window, cx);
                    this.refresh(window, cx);
                },
                Ok(Err(err)) => this.fail(err.to_string(), window, cx),
                Err(_) => this.fail(t::aurora::launcher_no_response(), window, cx),
            });
        });
    }

    fn preview(&mut self, point_id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview.as_ref().is_some_and(|(id, _)| *id == point_id) {
            self.preview = None;
            cx.notify();
            return;
        }
        self.preview = Some((point_id.clone(), None));
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::PreviewRestorePoint {
            id: self.instance_id,
            point_id: point_id.clone(),
            channel: tx,
        });
        self._preview_task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                match received {
                    Ok(Ok(diff)) => {
                        if this.preview.as_ref().is_some_and(|(id, _)| *id == point_id) {
                            this.preview = Some((point_id, Some(diff)));
                        }
                    },
                    Ok(Err(err)) => {
                        this.preview = None;
                        this.fail(err.to_string(), window, cx);
                    },
                    Err(_) => {
                        this.preview = None;
                        this.fail(t::aurora::launcher_no_response(), window, cx);
                    },
                }
                cx.notify();
            });
        });
    }

    fn restore(&mut self, point_id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy_message.is_some() || !self.stopped(cx) {
            return;
        }
        self.error = None;
        self.pending = None;
        self.preview = None;
        self.busy_message = Some(t::aurora::restore_points_restoring().into());
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::RestoreRestorePoint {
            id: self.instance_id,
            point_id,
            channel: tx,
        });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| match received {
                Ok(Ok(restored)) => {
                    Self::notify_success(
                        t::aurora::restore_points_restored_toast(&delta_text(&restored.diff)),
                        window,
                        cx,
                    );
                    this.refresh(window, cx);
                },
                Ok(Err(err)) => this.fail(err.to_string(), window, cx),
                Err(_) => this.fail(t::aurora::launcher_no_response(), window, cx),
            });
        });
    }

    fn delete(&mut self, point_id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy_message.is_some() {
            return;
        }
        self.error = None;
        self.pending = None;
        self.busy_message = Some(t::aurora::restore_points_deleting().into());
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::DeleteRestorePoint {
            id: self.instance_id,
            point_id,
            channel: tx,
        });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| match received {
                Ok(Ok(())) => this.refresh(window, cx),
                Ok(Err(err)) => this.fail(err.to_string(), window, cx),
                Err(_) => this.fail(t::aurora::launcher_no_response(), window, cx),
            });
        });
    }

    fn diff_list(diff: &RestorePointDiff, cx: &App) -> Div {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        if diff.added.is_empty() && diff.removed.is_empty() && diff.changed.is_empty() {
            return div().text_xs().text_color(muted).child(t::aurora::restore_points_no_changes());
        }
        let mut list = v_flex().gap(SPACE_1).text_xs().font_family("monospace");
        let groups = [
            ("+", theme.success, t::aurora::restore_points_adds(), &diff.added),
            ("\u{2212}", theme.danger, t::aurora::restore_points_removes(), &diff.removed),
            ("~", theme.warning, t::aurora::restore_points_replaces(), &diff.changed),
        ];
        for (sign, color, title, paths) in groups {
            if paths.is_empty() {
                continue;
            }
            list = list.child(div().text_color(muted).child(format!("{title} ({})", paths.len())));
            for path in paths.iter().take(PREVIEW_PATHS) {
                list = list.child(div().text_color(color).truncate().child(format!("{sign} {path}")));
            }
            if paths.len() > PREVIEW_PATHS {
                list = list
                    .child(div().text_color(muted).child(t::aurora::restore_points_more(paths.len() - PREVIEW_PATHS)));
            }
        }
        list
    }

    fn confirm_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let stopped = self.stopped(cx);
        let (point, is_restore) = match self.pending.as_ref()? {
            Pending::Restore(point) => (point, true),
            Pending::Delete(point) => (point, false),
        };
        let accent = if is_restore { theme.warning } else { theme.danger };
        let point_id = point.id.clone();
        let title = if is_restore {
            t::aurora::restore_points_confirm_restore_title(&format_timestamp(point.created_at_ms))
        } else {
            t::aurora::restore_points_confirm_delete_title(&format_timestamp(point.created_at_ms))
        };
        let body = if is_restore {
            t::aurora::restore_points_confirm_restore_body()
        } else {
            t::aurora::restore_points_confirm_delete_body()
        };
        let mut panel = v_flex()
            .w_full()
            .px(SPACE_3)
            .py(SPACE_2)
            .gap(SPACE_2)
            .border_1()
            .border_color(accent.opacity(0.6))
            .bg(accent.opacity(0.10))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().text_xs().text_color(muted).child(body));
        if is_restore
            && let Some((id, diff)) = &self.preview
            && *id == point.id
        {
            panel = panel.child(match diff {
                Some(diff) => Self::diff_list(diff, cx).into_any_element(),
                None => Spinner::new().small().into_any_element(),
            });
        }
        let confirm = if is_restore {
            Button::new("confirm_restore_point")
                .primary()
                .small()
                .compact()
                .label(t::aurora::restore_points_confirm_restore_button())
                .disabled(!stopped)
                .on_click(cx.listener(move |this, _, window, cx| this.restore(point_id.clone(), window, cx)))
        } else {
            Button::new("confirm_delete_restore_point")
                .danger()
                .small()
                .compact()
                .label(t::aurora::world_backups_delete())
                .on_click(cx.listener(move |this, _, window, cx| this.delete(point_id.clone(), window, cx)))
        };
        panel = panel.child(
            h_flex()
                .gap(SPACE_2)
                .justify_end()
                .child(
                    Button::new("cancel_restore_point_action")
                        .small()
                        .compact()
                        .label(t::common::cancel())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pending = None;
                            cx.notify();
                        })),
                )
                .child(confirm),
        );
        Some(panel.into_any_element())
    }

    fn timeline(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let border = theme.border;
        let busy = self.busy_message.is_some();
        let stopped = self.stopped(cx);
        let points = match &self.points {
            None if self.error.is_some() => return div().into_any_element(),
            None => {
                return h_flex()
                    .justify_center()
                    .p(SPACE_3)
                    .gap(SPACE_2)
                    .child(Spinner::new().small())
                    .child(div().text_sm().text_color(muted).child(t::aurora::restore_points_loading()))
                    .into_any_element();
            },
            Some(points) if points.is_empty() => {
                return components::well(cx)
                    .p(SPACE_3)
                    .text_sm()
                    .text_color(muted)
                    .child(t::aurora::restore_points_empty())
                    .into_any_element();
            },
            Some(points) => points.clone(),
        };

        let mut list = components::well(cx)
            .id("restore-points-timeline")
            .flex()
            .flex_col()
            .p(SPACE_2)
            .max_h(TIMELINE_HEIGHT)
            .overflow_y_scrollbar();
        let count = points.len();
        for (index, point) in points.into_iter().enumerate() {
            let mut facts = format!(
                "{} \u{b7} {}",
                t::aurora::restore_points_files(point.file_count),
                format_size(point.total_bytes)
            );
            if let Some(delta) = &point.delta_from_previous {
                facts.push_str(&format!(" \u{b7} {}", delta_text(delta)));
            }
            if !point.skipped_trees.is_empty() {
                facts.push_str(&format!(
                    " \u{b7} {}",
                    t::aurora::restore_points_skipped(&point.skipped_trees.join(", "))
                ));
            }
            // A dot on a vertical rail, newest at the top.
            let rail = v_flex()
                .flex_none()
                .w(rems(1.0))
                .items_center()
                .child(div().w(px(2.0)).h(SPACE_2).when(index > 0, |this| this.bg(border)))
                .child(div().size(rems(0.625)).bg(if index == 0 { primary } else { muted }))
                .child(div().w(px(2.0)).flex_1().min_h(SPACE_3).when(index + 1 < count, |this| this.bg(border)));
            let previewing = self.preview.as_ref().filter(|(id, _)| *id == point.id).map(|(_, diff)| diff.clone());
            let (for_preview, for_restore, for_delete) = (point.id.clone(), point.clone(), point.clone());
            let mut details = v_flex()
                .flex_1()
                .min_w_0()
                .gap(SPACE_1)
                .py(SPACE_1)
                .child(
                    h_flex()
                        .gap(SPACE_2)
                        .items_center()
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).truncate().child(point_title(&point)))
                        .child(div().text_xs().text_color(muted).child(format_timestamp(point.created_at_ms))),
                )
                .child(div().text_xs().text_color(muted).child(facts))
                .child(
                    h_flex()
                        .gap(SPACE_1)
                        .child(
                            Button::new(("preview_restore_point", index))
                                .small()
                                .compact()
                                .ghost()
                                .icon(PandoraIcon::Eye)
                                .label(t::aurora::restore_points_preview())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.preview(for_preview.clone(), window, cx)
                                })),
                        )
                        .child(
                            Button::new(("restore_point", index))
                                .small()
                                .compact()
                                .label(t::aurora::world_backups_restore())
                                .disabled(busy || !stopped)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let id = for_restore.id.clone();
                                    this.pending = Some(Pending::Restore(for_restore.clone()));
                                    if !this.preview.as_ref().is_some_and(|(preview, _)| *preview == id) {
                                        this.preview(id, window, cx);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("delete_restore_point", index))
                                .small()
                                .compact()
                                .ghost()
                                .danger()
                                .icon(PandoraIcon::Trash2)
                                .tooltip(t::aurora::world_backups_delete())
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pending = Some(Pending::Delete(for_delete.clone()));
                                    cx.notify();
                                })),
                        ),
                );
            if let Some(diff) = previewing {
                details = details.child(components::well(cx).p(SPACE_2).child(match diff {
                    Some(diff) => Self::diff_list(&diff, cx).into_any_element(),
                    None => Spinner::new().small().into_any_element(),
                }));
            }
            list = list.child(h_flex().w_full().gap(SPACE_2).items_stretch().child(rail).child(details));
        }
        list.into_any_element()
    }

    fn render(&mut self, modal: Dialog, _window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy_message.is_some();
        let stopped = self.stopped(cx);
        let create_bar = h_flex()
            .gap(SPACE_2)
            .w_full()
            .child(div().flex_1().child(Input::new(&self.label_input).small().disabled(busy || !stopped)))
            .child(
                Button::new("create_restore_point")
                    .primary()
                    .small()
                    .icon(PandoraIcon::Archive)
                    .label(t::aurora::restore_points_create())
                    .disabled(busy || !stopped)
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
            );
        let mut body = v_flex()
            .gap(SPACE_3)
            .child(div().text_xs().text_color(muted).child(t::aurora::restore_points_scope()))
            .child(create_bar);
        if !stopped {
            body = body.child(div().text_sm().text_color(muted).child(t::aurora::restore_points_running()));
        }
        if let Some(error) = &self.error {
            body = body.child(ErrorAlert::new(t::aurora::restore_points_title().into(), error.clone()));
        }
        if let Some(message) = &self.busy_message {
            body = body.child(
                h_flex()
                    .gap(SPACE_2)
                    .items_center()
                    .child(Spinner::new().small())
                    .child(div().text_sm().text_color(muted).child(message.clone())),
            );
        }
        if let Some(panel) = self.confirm_panel(cx) {
            body = body.child(panel);
        }
        body = body.child(self.timeline(cx));

        modal
            .overlay_closable(!busy)
            .keyboard(!busy)
            .close_button(!busy)
            .title(t::aurora::restore_points_title())
            .child(body)
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("close_restore_points")
                        .label(t::aurora::bisect_close())
                        .disabled(busy)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}

/// Opens the Restore Points timeline for an instance.
pub fn open_restore_points_modal(
    instance_id: InstanceID,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let state = cx.new(|cx| RestorePointsModalState::new(instance_id, backend_handle, window, cx));
    window.open_dialog(cx, move |modal, window, cx| {
        cx.update_entity(&state, |state, cx| state.render(modal, window, cx))
    });
}
