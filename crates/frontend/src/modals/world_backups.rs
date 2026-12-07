use std::sync::Arc;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceID, InstanceStatus},
    message::{MessageToBackend, WorldBackupSummary},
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

const BACKUP_LIST_HEIGHT: Rems = rems(18.75);

enum PendingAction {
    Restore(WorldBackupSummary),
    Delete(WorldBackupSummary),
}

struct WorldBackupsModalState {
    instance_id: InstanceID,
    instance: Option<Entity<InstanceEntry>>,
    world_dir: Arc<str>,
    world_title: SharedString,
    backend_handle: BackendHandle,
    label_input: Entity<InputState>,
    backups: Option<Vec<WorldBackupSummary>>,
    busy_message: Option<SharedString>,
    error: Option<SharedString>,
    pending_action: Option<PendingAction>,
    _task: Task<()>,
}

impl WorldBackupsModalState {
    fn new(
        instance_id: InstanceID,
        world_dir: Arc<str>,
        world_title: SharedString,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let label_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t::aurora::world_backups_label_placeholder())
                .clean_on_escape()
        });
        let instance = root::instance_entry(instance_id, cx);
        if let Some(instance) = &instance {
            cx.observe(instance, |_, _, cx| cx.notify()).detach();
        }
        let mut this = Self {
            instance_id,
            instance,
            world_dir,
            world_title,
            backend_handle,
            label_input,
            backups: None,
            busy_message: None,
            error: None,
            pending_action: None,
            _task: Task::ready(()),
        };
        this.refresh_list(window, cx);
        this
    }

    fn refresh_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::ListWorldBackups {
            id: self.instance_id,
            world_dir: self.world_dir.clone(),
            channel: tx,
        });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy_message = None;
                match received {
                    Ok(Ok(list)) => this.backups = Some(list),
                    Ok(Err(err)) => this.fail(err.to_string(), window, cx),
                    Err(_) => this.fail(t::aurora::launcher_no_response(), window, cx),
                }
                cx.notify();
            });
        });
    }

    fn fail(&mut self, message: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        let message = message.into();
        self.busy_message = None;
        self.error = Some(message.clone());
        push_action_error(message, window, cx);
        cx.notify();
    }

    fn instance_stopped(&self, cx: &App) -> bool {
        self.instance
            .as_ref()
            .is_some_and(|entry| entry.read(cx).status == InstanceStatus::NotRunning)
    }

    fn create_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy_message.is_some() || !self.instance_stopped(cx) {
            return;
        }
        let raw_label = self.label_input.read(cx).value().trim().to_owned();
        let label = (!raw_label.is_empty()).then(|| Arc::<str>::from(raw_label));

        self.error = None;
        self.pending_action = None;
        self.busy_message = Some(t::aurora::world_backups_creating().into());
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::CreateWorldBackup {
            id: self.instance_id,
            world_dir: self.world_dir.clone(),
            label,
            channel: tx,
        });
        let world_title = self.world_title.clone();
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| match received {
                Ok(Ok(_summary)) => {
                    this.label_input.update(cx, |input, cx| input.set_value("", window, cx));
                    let note: Notification = (
                        NotificationType::Success,
                        SharedString::from(t::aurora::world_backups_created_toast(&world_title)),
                    )
                        .into();
                    window.push_notification(note.autohide(true), cx);
                    this.refresh_list(window, cx);
                },
                Ok(Err(err)) => this.fail(err.to_string(), window, cx),
                Err(_) => this.fail(t::aurora::launcher_no_response(), window, cx),
            });
        });
    }

    fn restore_backup(&mut self, backup_id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy_message.is_some() || !self.instance_stopped(cx) {
            return;
        }
        self.error = None;
        self.pending_action = None;
        self.busy_message = Some(t::aurora::world_backups_restoring().into());
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::RestoreWorldBackup {
            id: self.instance_id,
            world_dir: self.world_dir.clone(),
            backup_id,
            channel: tx,
        });
        let world_title = self.world_title.clone();
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| match received {
                Ok(Ok(_pre_restore)) => {
                    let note: Notification = (
                        NotificationType::Success,
                        SharedString::from(t::aurora::world_backups_restored_toast(&world_title)),
                    )
                        .into();
                    window.push_notification(note.autohide(true), cx);
                    this.refresh_list(window, cx);
                },
                Ok(Err(err)) => this.fail(err.to_string(), window, cx),
                Err(_) => this.fail(t::aurora::launcher_no_response(), window, cx),
            });
        });
    }

    fn delete_backup(&mut self, backup_id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy_message.is_some() {
            return;
        }
        self.error = None;
        self.pending_action = None;
        self.busy_message = Some(t::aurora::world_backups_deleting().into());
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::DeleteWorldBackup {
            id: self.instance_id,
            world_dir: self.world_dir.clone(),
            backup_id,
            channel: tx,
        });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| match received {
                Ok(Ok(())) => {
                    let note: Notification =
                        (NotificationType::Info, SharedString::from(t::aurora::world_backups_deleted_toast())).into();
                    window.push_notification(note.autohide(true), cx);
                    this.refresh_list(window, cx);
                },
                Ok(Err(err)) => this.fail(err.to_string(), window, cx),
                Err(_) => this.fail(t::aurora::launcher_no_response(), window, cx),
            });
        });
    }

    fn render(&mut self, modal: Dialog, _window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let busy = self.busy_message.is_some();
        let stopped = self.instance_stopped(cx);
        let can_create = stopped && !busy && (self.backups.is_some() || self.error.is_some());

        let create_bar = h_flex()
            .gap(SPACE_2)
            .w_full()
            .child(div().flex_1().child(Input::new(&self.label_input).small().disabled(busy || !stopped)))
            .child(
                Button::new("create_world_backup")
                    .primary()
                    .small()
                    .icon(PandoraIcon::Archive)
                    .label(t::aurora::world_backups_create())
                    .disabled(!can_create)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.create_backup(window, cx);
                    })),
            );

        let mut body = v_flex().gap(SPACE_3).child(create_bar);
        if !stopped {
            body = body.child(div().text_sm().text_color(muted).child(t::aurora::world_backups_running()));
        }

        if let Some(error) = &self.error {
            body = body.child(ErrorAlert::new(t::aurora::world_backups_button().into(), error.clone()));
        }

        if let Some(busy_msg) = &self.busy_message {
            body = body.child(
                h_flex()
                    .gap(SPACE_2)
                    .items_center()
                    .child(Spinner::new().small())
                    .child(div().text_sm().text_color(muted).child(busy_msg.clone())),
            );
        }

        if let Some(pending) = &self.pending_action {
            match pending {
                PendingAction::Restore(backup) => {
                    let backup_id = backup.id.clone();
                    let label = display_backup_name(backup);
                    let accent = theme.warning;
                    body = body.child(
                        v_flex()
                            .w_full()
                            .px(SPACE_3)
                            .py(SPACE_2)
                            .gap(SPACE_2)
                            .border_1()
                            .border_color(accent.opacity(0.6))
                            .bg(accent.opacity(0.10))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t::aurora::world_backups_confirm_restore_title(&label)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(t::aurora::world_backups_confirm_restore_body()),
                            )
                            .child(
                                h_flex()
                                    .gap(SPACE_2)
                                    .justify_end()
                                    .child(
                                        Button::new("cancel_restore")
                                            .small()
                                            .compact()
                                            .label(t::common::cancel())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.pending_action = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("confirm_restore")
                                            .primary()
                                            .small()
                                            .compact()
                                            .label(t::aurora::world_backups_confirm_restore_button())
                                            .disabled(!stopped)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.restore_backup(backup_id.clone(), window, cx);
                                            })),
                                    ),
                            ),
                    );
                },
                PendingAction::Delete(backup) => {
                    let backup_id = backup.id.clone();
                    let label = display_backup_name(backup);
                    let accent = theme.danger;
                    body = body.child(
                        v_flex()
                            .w_full()
                            .px(SPACE_3)
                            .py(SPACE_2)
                            .gap(SPACE_2)
                            .border_1()
                            .border_color(accent.opacity(0.6))
                            .bg(accent.opacity(0.10))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t::aurora::world_backups_confirm_delete_title(&label)),
                            )
                            .child(
                                div().text_xs().text_color(muted).child(t::aurora::world_backups_confirm_delete_body()),
                            )
                            .child(
                                h_flex()
                                    .gap(SPACE_2)
                                    .justify_end()
                                    .child(
                                        Button::new("cancel_delete")
                                            .small()
                                            .compact()
                                            .label(t::common::cancel())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.pending_action = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("confirm_delete")
                                            .danger()
                                            .small()
                                            .compact()
                                            .label(t::aurora::world_backups_delete())
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.delete_backup(backup_id.clone(), window, cx);
                                            })),
                                    ),
                            ),
                    );
                },
            }
        }

        let list_section: AnyElement = match &self.backups {
            None if self.error.is_some() => div().into_any_element(),
            None => h_flex()
                .justify_center()
                .p(SPACE_3)
                .gap(SPACE_2)
                .child(Spinner::new().small())
                .child(div().text_sm().text_color(muted).child(t::aurora::world_backups_loading()))
                .into_any_element(),
            Some(backups) if backups.is_empty() => components::well(cx)
                .p(SPACE_3)
                .text_sm()
                .text_color(muted)
                .child(t::aurora::world_backups_empty())
                .into_any_element(),
            Some(backups) => {
                let mut list = components::well(cx)
                    .id("world-backups-list")
                    .flex()
                    .flex_col()
                    .p(SPACE_2)
                    .gap(SPACE_2)
                    .max_h(BACKUP_LIST_HEIGHT)
                    .overflow_y_scrollbar();

                for (index, backup) in backups.iter().enumerate() {
                    if index > 0 {
                        list = list.child(components::groove());
                    }
                    let title = display_backup_name(backup);
                    let meta =
                        format!("{} \u{b7} {}", format_timestamp(backup.created_at_ms), format_size(backup.size_bytes));
                    let backup_for_restore = backup.clone();
                    let backup_for_delete = backup.clone();

                    list = list.child(
                        h_flex()
                            .w_full()
                            .gap(SPACE_2)
                            .items_center()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(SPACE_1)
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).truncate().child(title))
                                    .child(div().text_xs().text_color(muted).child(meta)),
                            )
                            .child(
                                Button::new(("restore_backup", index))
                                    .small()
                                    .compact()
                                    .label(t::aurora::world_backups_restore())
                                    .disabled(busy || !stopped)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pending_action = Some(PendingAction::Restore(backup_for_restore.clone()));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("delete_backup", index))
                                    .ghost()
                                    .danger()
                                    .small()
                                    .icon(PandoraIcon::Trash2)
                                    .tooltip(t::aurora::world_backups_delete())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pending_action = Some(PendingAction::Delete(backup_for_delete.clone()));
                                        cx.notify();
                                    })),
                            ),
                    );
                }
                list.into_any_element()
            },
        };

        body = body.child(list_section);

        modal
            .overlay_closable(!busy)
            .keyboard(!busy)
            .close_button(!busy)
            .title(t::aurora::world_backups_title(&self.world_title))
            .child(body)
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("close_world_backups")
                        .label(t::aurora::bisect_close())
                        .disabled(busy)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}

fn display_backup_name(backup: &WorldBackupSummary) -> String {
    match backup.label.as_deref() {
        Some("pre restore") => t::aurora::world_backups_pre_restore_label().to_owned(),
        Some(label) if !label.trim().is_empty() => label.to_owned(),
        _ => t::aurora::world_backups_manual_label().to_owned(),
    }
}

fn format_timestamp(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "Unknown time".to_owned())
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

/// Opens the local World Backups dialog for a singleplayer world on an instance.
pub fn open_world_backups_modal(
    instance_id: InstanceID,
    world_dir: Arc<str>,
    world_title: SharedString,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let state =
        cx.new(|cx| WorldBackupsModalState::new(instance_id, world_dir, world_title, backend_handle, window, cx));
    window.open_dialog(cx, move |modal, window, cx| {
        cx.update_entity(&state, |state, cx| state.render(modal, window, cx))
    });
}
