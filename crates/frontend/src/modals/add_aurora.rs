use std::sync::Arc;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceContentID, InstanceID},
    message::{
        AuroraAddPreview, AuroraConflictResolution, AuroraInstanceStatus, AuroraModConflict, AuroraProduct,
        AuroraRollbackInfo, AuroraUpdateReview, MessageToBackend,
    },
    modal_action::ModalAction,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    dialog::Dialog,
    h_flex,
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
    readiness::push_action_error,
    root,
};

const RELEASE_NOTES_HEIGHT: Rems = rems(11.25);
const CONFLICT_LIST_HEIGHT: Rems = rems(14.0);

fn product_name(product: AuroraProduct) -> &'static str {
    match product {
        AuroraProduct::Client => t::aurora::client_name(),
        AuroraProduct::Ephemera => t::aurora::ephemera_name(),
    }
}

pub(super) fn join_conflict_names(conflicts: &[AuroraModConflict]) -> String {
    let mut names = Vec::new();
    for conflict in conflicts {
        if !names.iter().any(|existing: &String| existing == conflict.display_name.as_ref()) {
            names.push(conflict.display_name.to_string());
        }
    }
    names.join(", ")
}

/// Starts installing Aurora Client or Ephemera into an existing Fabric instance and opens the progress modal.
pub fn start_add_aurora_product(
    instance_id: InstanceID,
    product: AuroraProduct,
    conflict_resolution: AuroraConflictResolution,
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    if !root::instance_is_stopped(instance_id, cx) {
        push_action_error(t::aurora::close_minecraft_first(), window, cx);
        return;
    }
    let modal_action = ModalAction::default();
    backend_handle.send(MessageToBackend::AddAuroraProduct {
        id: instance_id,
        product,
        conflict_resolution,
        modal_action: modal_action.clone(),
    });
    let name = product_name(product);
    crate::modals::generic::show_modal(
        window,
        cx,
        t::aurora::adding_product(name).into(),
        t::aurora::add_product_error(name).into(),
        modal_action,
    );
}

enum PreviewState {
    Checking,
    Conflicts(AuroraAddPreview),
    Error(SharedString),
}

struct AddAuroraModalState {
    instance_id: InstanceID,
    product: AuroraProduct,
    backend_handle: BackendHandle,
    state: PreviewState,
    _task: Task<()>,
}

impl AddAuroraModalState {
    fn new(
        instance_id: InstanceID,
        product: AuroraProduct,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, rx) = tokio::sync::oneshot::channel();
        backend_handle.send(MessageToBackend::PreviewAddAuroraProduct {
            id: instance_id,
            product,
            channel: tx,
        });

        let task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| match received {
                Ok(Ok(preview)) if preview.conflicts.is_empty() => {
                    let backend_handle = this.backend_handle.clone();
                    let instance_id = this.instance_id;
                    let product = this.product;
                    window.close_dialog(cx);
                    start_add_aurora_product(
                        instance_id,
                        product,
                        AuroraConflictResolution::DisableConflicts,
                        &backend_handle,
                        window,
                        cx,
                    );
                },
                Ok(Ok(preview)) => {
                    this.state = PreviewState::Conflicts(preview);
                    cx.notify();
                },
                Ok(Err(error)) => {
                    this.state = PreviewState::Error(SharedString::from(error.to_string()));
                    push_action_error(error.to_string(), window, cx);
                    cx.notify();
                },
                Err(_) => {
                    this.state = PreviewState::Error(t::aurora::launcher_no_response().into());
                    push_action_error(t::aurora::launcher_no_response(), window, cx);
                    cx.notify();
                },
            });
        });

        Self {
            instance_id,
            product,
            backend_handle,
            state: PreviewState::Checking,
            _task: task,
        }
    }

    fn render(&mut self, modal: Dialog, _window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let name = product_name(self.product);
        match &self.state {
            PreviewState::Checking => modal
                .overlay_closable(false)
                .title(t::aurora::adding_product(name))
                .child(
                    h_flex()
                        .gap(SPACE_2)
                        .py(SPACE_2)
                        .items_center()
                        .child(Spinner::new().small())
                        .child(div().text_sm().child(t::aurora::checking_release(name))),
                )
                .children(crate::settings::download_panel("add-release-limit", cx))
                .footer(
                    h_flex().w_full().justify_end().child(
                        Button::new("cancel")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                ),
            PreviewState::Error(error) => {
                modal
                    .overlay_closable(true)
                    .title(t::aurora::adding_product(name))
                    .child(ErrorAlert::new(t::aurora::add_product_error(name).into(), error.clone()))
                    .footer(h_flex().w_full().justify_end().child(
                        Button::new("ok").label(t::common::ok()).on_click(|_, window, cx| window.close_dialog(cx)),
                    ))
            },
            PreviewState::Conflicts(preview) => {
                let muted = cx.theme().muted_foreground;
                let allow_keep = self.product == AuroraProduct::Ephemera
                    && !preview.conflicts.iter().any(|conflict| conflict.is_declared_break);

                let mut list = components::well(cx)
                    .id("aurora-conflict-list")
                    .flex()
                    .flex_col()
                    .p(SPACE_2)
                    .gap(SPACE_2)
                    .max_h(CONFLICT_LIST_HEIGHT)
                    .overflow_y_scrollbar();
                for (index, conflict) in preview.conflicts.iter().enumerate() {
                    if index > 0 {
                        list = list.child(components::groove());
                    }
                    list = list.child(
                        v_flex()
                            .gap(SPACE_1)
                            .child(
                                h_flex()
                                    .gap(SPACE_2)
                                    .flex_wrap()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(SharedString::from(conflict.display_name.to_string())),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(SharedString::from(conflict.file_name.to_string())),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(SharedString::from(conflict.reason.to_string())),
                            ),
                    );
                }

                let mut body = v_flex()
                    .gap(SPACE_3)
                    .child(div().text_sm().child(t::aurora::conflict_dialog_body(name)))
                    .child(list);

                if preview.will_install_fabric_api {
                    body = body
                        .child(div().text_xs().text_color(muted).child(t::aurora::conflict_will_install_fabric_api()));
                }
                if let Some((from, to)) = &preview.fabric_loader_upgrade {
                    body = body.child(
                        div().text_xs().text_color(muted).child(t::aurora::conflict_will_raise_loader(from, to)),
                    );
                }

                let instance_id = self.instance_id;
                let product = self.product;
                let backend_disable = self.backend_handle.clone();
                let backend_keep = self.backend_handle.clone();

                let mut footer = h_flex().gap(SPACE_2).w_full().justify_end().child(
                    Button::new("cancel")
                        .label(t::common::cancel())
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                );
                if allow_keep {
                    footer = footer.child(
                        Button::new("keep_conflicts").label(t::aurora::conflict_keep_and_install()).on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                                start_add_aurora_product(
                                    instance_id,
                                    product,
                                    AuroraConflictResolution::KeepConflicts,
                                    &backend_keep,
                                    window,
                                    cx,
                                );
                            },
                        ),
                    );
                }
                footer = footer.child(
                    Button::new("disable_conflicts")
                        .primary()
                        .label(t::aurora::conflict_disable_and_install())
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            start_add_aurora_product(
                                instance_id,
                                product,
                                AuroraConflictResolution::DisableConflicts,
                                &backend_disable,
                                window,
                                cx,
                            );
                        }),
                );

                modal
                    .overlay_closable(false)
                    .title(t::aurora::conflict_dialog_title(name, &preview.version))
                    .child(body)
                    .footer(footer)
            },
        }
    }
}

/// Discovers the newest compatible release of `product` for an existing Fabric instance, prompts if any enabled mods
/// conflict, and installs it.
pub fn open_add_aurora_product(
    instance_id: InstanceID,
    product: AuroraProduct,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    if !root::instance_is_stopped(instance_id, cx) {
        push_action_error(t::aurora::close_minecraft_first(), window, cx);
        return;
    }
    let state = cx.new(|cx| AddAuroraModalState::new(instance_id, product, backend_handle, window, cx));
    window.open_dialog(cx, move |modal, window, cx| {
        cx.update_entity(&state, |state, cx| state.render(modal, window, cx))
    });
}

/// Prompts the user before re-enabling a disabled Ephemera JAR while conflicting renderer mods are enabled.
pub fn open_enable_ephemera_conflict_dialog(
    instance_id: InstanceID,
    ephemera_file_name: Arc<str>,
    conflicts: Vec<AuroraModConflict>,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    if !root::instance_is_stopped(instance_id, cx) {
        push_action_error(t::aurora::close_minecraft_first(), window, cx);
        return;
    }
    let names = join_conflict_names(&conflicts);
    let conflict_files: Vec<Arc<str>> = conflicts.into_iter().map(|c| c.file_name).collect();
    window.open_dialog(cx, move |dialog, _, _| {
        let backend_disable = backend_handle.clone();
        let backend_keep = backend_handle.clone();
        let ephemera_disable = ephemera_file_name.clone();
        let ephemera_keep = ephemera_file_name.clone();
        let conflict_files = conflict_files.clone();
        dialog
            .overlay_closable(true)
            .title(t::aurora::enable_ephemera_conflict_title(&names))
            .child(div().text_sm().child(t::aurora::enable_ephemera_conflict_body(&names)))
            .footer(
                h_flex()
                    .gap(SPACE_2)
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("cancel")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(Button::new("enable_anyway").label(t::aurora::enable_anyway()).on_click(
                        move |_, window, cx| {
                            backend_keep.send(MessageToBackend::SetModsEnabledByFilename {
                                id: instance_id,
                                file_names: vec![ephemera_keep.clone()],
                                enabled: true,
                            });
                            window.close_dialog(cx);
                        },
                    ))
                    .child(
                        Button::new("disable_and_enable")
                            .primary()
                            .label(t::aurora::disable_and_enable_ephemera())
                            .on_click(move |_, window, cx| {
                                let changes = conflict_files
                                    .iter()
                                    .map(|name| (name.clone(), false))
                                    .chain([(ephemera_disable.clone(), true)])
                                    .collect();
                                backend_disable.send(MessageToBackend::SetModsEnabled { id: instance_id, changes });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

fn confirm_disable_mods(
    instance_id: InstanceID,
    names: &str,
    file_names: Vec<Arc<str>>,
    backend: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let message = t::aurora::disable_mods_confirm_body(names);
    confirm_action(
        t::aurora::disable_mods_confirm_title(),
        message,
        t::aurora::disable_conflicting(),
        move |window, cx| {
            if !root::instance_is_stopped(instance_id, cx) {
                push_action_error(t::aurora::close_minecraft_first(), window, cx);
                return;
            }
            backend.send(MessageToBackend::SetModsEnabledByFilename {
                id: instance_id,
                file_names: file_names.clone(),
                enabled: false,
            });
        },
        window,
        cx,
    );
}

pub(crate) fn confirm_action(
    title: &'static str,
    message: impl Into<SharedString>,
    label: &'static str,
    on_confirm: impl Fn(&mut Window, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let message = message.into();
    window.open_dialog(cx, move |dialog, _, _| {
        let on_confirm = on_confirm.clone();
        dialog.title(title).child(div().text_sm().child(message.clone())).footer(
            h_flex()
                .w_full()
                .gap(SPACE_2)
                .justify_end()
                .child(
                    Button::new("cancel")
                        .label(t::common::cancel())
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(Button::new("confirm").danger().label(label).on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    on_confirm(window, cx);
                })),
        )
    });
}

/// Renders the detected conflicts and their available resolutions.
pub fn render_conflict_banners(
    instance_id: InstanceID,
    status: &AuroraInstanceStatus,
    backend_handle: &BackendHandle,
    disabled: bool,
    cx: &App,
) -> Option<AnyElement> {
    if status.active_ephemera_conflicts.is_empty() && status.active_client_breaks.is_empty() {
        return None;
    }

    let warning = cx.theme().warning;
    let muted = cx.theme().muted_foreground;
    let mut stack = v_flex().gap(SPACE_2).w_full();
    for (id, conflicts) in [
        ("ephemera", &status.active_ephemera_conflicts),
        ("aurora-client", &status.active_client_breaks),
    ] {
        if conflicts.is_empty() {
            continue;
        }
        let names = join_conflict_names(conflicts);
        let text = if id == "ephemera" {
            t::aurora::active_ephemera_conflict(&names)
        } else {
            t::aurora::active_client_breaks(&names)
        };
        let file_names: Vec<_> = conflicts.iter().map(|conflict| conflict.file_name.clone()).collect();
        let backend = backend_handle.clone();
        let mut content = components::well(cx)
            .flex()
            .flex_col()
            .gap(SPACE_2)
            .p(SPACE_2)
            .child(div().text_sm().text_color(warning).child(text));
        if id == "aurora-client" {
            let detail = conflicts.iter().map(|conflict| conflict.reason.as_ref()).collect::<Vec<_>>().join(". ");
            content = content.child(div().text_xs().text_color(muted).child(detail));
        }

        let mut actions = h_flex().flex_wrap().gap(SPACE_2).child(
            Button::new(SharedString::from(format!("disable-conflicts-{id}")))
                .small()
                .compact()
                .label(t::aurora::disable_conflicting())
                .disabled(disabled)
                .on_click(move |_, window, cx| {
                    confirm_disable_mods(instance_id, &names, file_names.clone(), backend.clone(), window, cx);
                }),
        );
        if id == "ephemera"
            && let Some(ephemera) = status.ephemera_installed.as_ref().filter(|entry| entry.enabled)
        {
            let file_name = ephemera.file_name.clone();
            let backend = backend_handle.clone();
            actions = actions.child(
                Button::new("disable_ephemera")
                    .small()
                    .compact()
                    .label(t::aurora::disable_ephemera())
                    .disabled(disabled)
                    .on_click(move |_, window, cx| {
                        confirm_disable_mods(
                            instance_id,
                            t::aurora::ephemera_name(),
                            vec![file_name.clone()],
                            backend.clone(),
                            window,
                            cx,
                        );
                    }),
            );
        }
        stack = stack.child(content.child(actions));
    }
    Some(stack.into_any_element())
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Applies a reviewed Aurora Client or Ephemera update and shows the progress modal.
pub fn start_apply_aurora_update(
    instance_id: InstanceID,
    content_id: InstanceContentID,
    product: AuroraProduct,
    conflict_resolution: AuroraConflictResolution,
    backend_handle: &BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    if !root::instance_is_stopped(instance_id, cx) {
        push_action_error(t::aurora::close_minecraft_first(), window, cx);
        return;
    }
    let modal_action = ModalAction::default();
    backend_handle.send(MessageToBackend::ApplyAuroraUpdate {
        id: instance_id,
        content_id,
        conflict_resolution,
        modal_action: modal_action.clone(),
    });
    let name = product_name(product);
    crate::modals::generic::show_modal(
        window,
        cx,
        t::aurora::updating_product(name).into(),
        t::aurora::update_product_error(name).into(),
        modal_action,
    );
}

enum UpdateReviewState {
    Loading,
    Ready(AuroraUpdateReview),
    Error(SharedString),
}

struct ReviewAuroraUpdateModalState {
    instance_id: InstanceID,
    backend_handle: BackendHandle,
    state: UpdateReviewState,
    _task: Task<()>,
}

impl ReviewAuroraUpdateModalState {
    fn new(
        instance_id: InstanceID,
        content_id: InstanceContentID,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, rx) = tokio::sync::oneshot::channel();
        backend_handle.send(MessageToBackend::PreviewAuroraUpdate {
            id: instance_id,
            content_id,
            channel: tx,
        });

        let task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.state = match received {
                    Ok(Ok(review)) => UpdateReviewState::Ready(review),
                    error => {
                        let message = match error {
                            Ok(Err(err)) => SharedString::from(err.to_string()),
                            _ => t::aurora::launcher_no_response().into(),
                        };
                        push_action_error(message.clone(), window, cx);
                        UpdateReviewState::Error(message)
                    },
                };
                cx.notify();
            });
        });

        Self {
            instance_id,
            backend_handle,
            state: UpdateReviewState::Loading,
            _task: task,
        }
    }

    fn render(&mut self, modal: Dialog, _window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        match &self.state {
            UpdateReviewState::Loading => modal
                .overlay_closable(false)
                .title(t::aurora::update_review_loading())
                .child(
                    h_flex()
                        .gap(SPACE_2)
                        .py(SPACE_2)
                        .items_center()
                        .child(Spinner::new().small())
                        .child(div().text_sm().child(t::aurora::update_review_loading())),
                )
                .children(crate::settings::download_panel("review-release-limit", cx))
                .footer(
                    h_flex().w_full().justify_end().child(
                        Button::new("cancel")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                ),
            UpdateReviewState::Error(error) => {
                modal
                    .overlay_closable(true)
                    .title(t::aurora::update_review_error())
                    .child(ErrorAlert::new(t::aurora::update_review_error().into(), error.clone()))
                    .footer(h_flex().w_full().justify_end().child(
                        Button::new("ok").label(t::common::ok()).on_click(|_, window, cx| window.close_dialog(cx)),
                    ))
            },
            UpdateReviewState::Ready(review) => {
                let name = product_name(review.product);
                let muted = cx.theme().muted_foreground;
                let short_sha: String = review.sha256.chars().take(12).collect();
                let versions_text = t::aurora::update_review_versions(&review.current_version, &review.new_version);

                let mut body = v_flex()
                    .gap(SPACE_3)
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap(SPACE_2)
                            .items_center()
                            .child(components::chip(versions_text, true, cx))
                            .child(components::chip(format_bytes(review.size_bytes), false, cx))
                            .child(components::chip(t::aurora::update_review_verified(&short_sha), false, cx)),
                    )
                    .child(div().text_xs().text_color(muted).child(t::aurora::update_review_rollback_note()));

                if let Some((from, to)) = &review.fabric_loader_upgrade {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(t::aurora::conflict_will_raise_loader(from, to)),
                    );
                }

                if !review.notes.trim().is_empty() {
                    body = body.child(
                        v_flex()
                            .gap(SPACE_1)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child(t::aurora::update_review_notes_heading()),
                            )
                            .child(
                                components::well(cx)
                                    .id("aurora_update_notes")
                                    .overflow_y_scrollbar()
                                    .max_h(RELEASE_NOTES_HEIGHT)
                                    .p(SPACE_2)
                                    .text_xs()
                                    .child(SharedString::from(review.notes.to_string())),
                            ),
                    );
                }

                if !review.conflicts.is_empty() {
                    let mut list = components::well(cx)
                        .id("aurora-conflict-list")
                        .flex()
                        .flex_col()
                        .p(SPACE_2)
                        .gap(SPACE_2)
                        .max_h(CONFLICT_LIST_HEIGHT)
                        .overflow_y_scrollbar();
                    for (index, conflict) in review.conflicts.iter().enumerate() {
                        if index > 0 {
                            list = list.child(components::groove());
                        }
                        list = list.child(
                            v_flex()
                                .gap(SPACE_1)
                                .child(
                                    h_flex()
                                        .gap(SPACE_2)
                                        .items_center()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(SharedString::from(conflict.display_name.to_string())),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(SharedString::from(conflict.file_name.to_string())),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(SharedString::from(conflict.reason.to_string())),
                                ),
                        );
                    }
                    body = body.child(
                        v_flex()
                            .gap(SPACE_1)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().warning)
                                    .child(t::aurora::update_review_conflicts_heading()),
                            )
                            .child(list),
                    );
                }

                let instance_id = self.instance_id;
                let content_id = review.content_id;
                let product = review.product;
                let has_conflicts = !review.conflicts.is_empty();
                let allow_keep = product == AuroraProduct::Ephemera
                    && !review.conflicts.iter().any(|conflict| conflict.is_declared_break);

                let mut footer = h_flex().gap(SPACE_2).w_full().justify_end().child(
                    Button::new("cancel")
                        .label(t::common::cancel())
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                );

                if has_conflicts {
                    if allow_keep {
                        let backend_keep = self.backend_handle.clone();
                        footer = footer.child(
                            Button::new("update_keep_conflicts")
                                .label(t::aurora::update_review_keep_and_apply())
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    start_apply_aurora_update(
                                        instance_id,
                                        content_id,
                                        product,
                                        AuroraConflictResolution::KeepConflicts,
                                        &backend_keep,
                                        window,
                                        cx,
                                    );
                                }),
                        );
                    }
                    let backend_disable = self.backend_handle.clone();
                    footer = footer.child(
                        Button::new("update_disable_conflicts")
                            .primary()
                            .label(t::aurora::update_review_disable_and_apply())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                start_apply_aurora_update(
                                    instance_id,
                                    content_id,
                                    product,
                                    AuroraConflictResolution::DisableConflicts,
                                    &backend_disable,
                                    window,
                                    cx,
                                );
                            }),
                    );
                } else {
                    let backend_apply = self.backend_handle.clone();
                    footer = footer.child(
                        Button::new("apply_aurora_update")
                            .primary()
                            .label(t::aurora::update_review_apply(name))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                start_apply_aurora_update(
                                    instance_id,
                                    content_id,
                                    product,
                                    AuroraConflictResolution::DisableConflicts,
                                    &backend_apply,
                                    window,
                                    cx,
                                );
                            }),
                    );
                }

                modal
                    .overlay_closable(false)
                    .title(t::aurora::update_review_title(name))
                    .child(body)
                    .footer(footer)
            },
        }
    }
}

/// Opens the review dialog for a pending Aurora Client or Ephemera update before applying it.
pub fn open_review_aurora_update(
    instance_id: InstanceID,
    content_id: InstanceContentID,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    if !root::instance_is_stopped(instance_id, cx) {
        push_action_error(t::aurora::close_minecraft_first(), window, cx);
        return;
    }
    let state = cx.new(|cx| ReviewAuroraUpdateModalState::new(instance_id, content_id, backend_handle, window, cx));
    window.open_dialog(cx, move |modal, window, cx| {
        cx.update_entity(&state, |state, cx| state.render(modal, window, cx))
    });
}

fn open_rollback_confirm_dialog(
    instance_id: InstanceID,
    info: AuroraRollbackInfo,
    backend_handle: BackendHandle,
    on_done: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
    window: &mut Window,
    cx: &mut App,
) {
    let name = product_name(info.product);
    let previous = info.previous_version.clone();
    let current = info.updated_to_version.clone();
    let previous_loader = info.previous_pinned_loader.clone();
    let product = info.product;

    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let backend = backend_handle.clone();
        let on_done = on_done.clone();

        let mut body = v_flex()
            .gap(SPACE_2)
            .child(div().text_sm().child(t::aurora::rollback_confirm_body(&previous, &current)));
        if let Some(loader) = &previous_loader {
            body = body.child(div().text_xs().text_color(muted).child(t::aurora::rollback_confirm_loader(loader)));
        }

        dialog
            .overlay_closable(true)
            .title(t::aurora::rollback_confirm_title(name, &previous))
            .child(body)
            .footer(
                h_flex()
                    .gap(SPACE_2)
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("cancel")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm_rollback")
                            .primary()
                            .label(t::aurora::rollback_button(&previous))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                if !root::instance_is_stopped(instance_id, cx) {
                                    push_action_error(t::aurora::close_minecraft_first(), window, cx);
                                    return;
                                }
                                let (tx, rx) = tokio::sync::oneshot::channel();
                                backend.send(MessageToBackend::RollbackAuroraProduct {
                                    id: instance_id,
                                    product,
                                    channel: tx,
                                });
                                let on_done = on_done.clone();
                                window
                                    .spawn(cx, async move |cx| {
                                        let result = rx.await;
                                        _ = cx.update(|window, cx| {
                                            match result {
                                                Ok(Ok(msg)) => {
                                                    let note: Notification = (
                                                        NotificationType::Success,
                                                        SharedString::from(msg.to_string()),
                                                    )
                                                        .into();
                                                    window.push_notification(note.autohide(true), cx);
                                                },
                                                Ok(Err(err)) => {
                                                    let note: Notification = (
                                                        NotificationType::Warning,
                                                        SharedString::from(err.to_string()),
                                                    )
                                                        .into();
                                                    window.push_notification(note.autohide(true), cx);
                                                },
                                                Err(_) => {
                                                    push_action_error(t::aurora::launcher_no_response(), window, cx);
                                                },
                                            }
                                            on_done(window, cx);
                                        });
                                    })
                                    .detach();
                            }),
                    ),
            )
    });
}

/// Renders compact rollback strips for any saved previous Aurora Client or Ephemera JAR on an instance.
pub fn render_rollback_banners(
    instance_id: InstanceID,
    status: &AuroraInstanceStatus,
    backend_handle: &BackendHandle,
    on_done: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
    disabled: bool,
    cx: &App,
) -> Option<AnyElement> {
    if !crate::interface_config::InterfaceConfig::get(cx).manual_updates {
        return None;
    }
    let entries: Vec<&AuroraRollbackInfo> = [status.client_rollback.as_ref(), status.ephemera_rollback.as_ref()]
        .into_iter()
        .flatten()
        .collect();
    if entries.is_empty() {
        return None;
    }

    let mut stack = v_flex().gap(SPACE_2).w_full();

    for info in entries {
        let name = product_name(info.product);
        let id_suffix: usize = match info.product {
            AuroraProduct::Client => 0,
            AuroraProduct::Ephemera => 1,
        };
        let info_clone = info.clone();
        let backend_rollback = backend_handle.clone();
        let backend_discard = backend_handle.clone();
        let on_done_rollback = on_done.clone();
        let on_done_discard = on_done.clone();
        let product = info.product;
        let discard_text = t::aurora::rollback_discard_confirm(name, &info.previous_version);

        stack = stack.child(
            components::well(cx)
                .flex()
                .flex_col()
                .w_full()
                .p(SPACE_2)
                .gap(SPACE_2)
                .child(div().text_sm().child(t::aurora::rollback_banner_text(
                    name,
                    &info.updated_to_version,
                    &info.previous_version,
                )))
                .child(
                    h_flex()
                        .gap(SPACE_2)
                        .flex_wrap()
                        .child(
                            Button::new(("rollback_aurora", id_suffix))
                                .small()
                                .compact()
                                .label(t::aurora::rollback_button(&info.previous_version))
                                .disabled(disabled)
                                .on_click(move |_, window, cx| {
                                    open_rollback_confirm_dialog(
                                        instance_id,
                                        info_clone.clone(),
                                        backend_rollback.clone(),
                                        on_done_rollback.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                        )
                        .child(
                            Button::new(("discard_rollback_aurora", id_suffix))
                                .ghost()
                                .small()
                                .compact()
                                .label(t::aurora::rollback_discard())
                                .on_click(move |_, window, cx| {
                                    let backend = backend_discard.clone();
                                    let on_done = on_done_discard.clone();
                                    confirm_action(
                                        t::aurora::rollback_discard_title(),
                                        discard_text.clone(),
                                        t::aurora::rollback_discard(),
                                        move |window, cx| {
                                            let (tx, rx) = tokio::sync::oneshot::channel();
                                            backend.send(MessageToBackend::DiscardAuroraRollback {
                                                id: instance_id,
                                                product,
                                                channel: tx,
                                            });
                                            let on_done = on_done.clone();
                                            window
                                                .spawn(cx, async move |cx| {
                                                    let result = rx.await;
                                                    _ = cx.update(|window, cx| {
                                                        match result {
                                                            Ok(Ok(())) => {
                                                                let note: Notification = (
                                                                    NotificationType::Success,
                                                                    t::aurora::rollback_discard_done(),
                                                                )
                                                                    .into();
                                                                window.push_notification(note.autohide(true), cx);
                                                            },
                                                            Ok(Err(err)) => {
                                                                push_action_error(err.to_string(), window, cx)
                                                            },
                                                            Err(_) => push_action_error(
                                                                t::aurora::launcher_no_response(),
                                                                window,
                                                                cx,
                                                            ),
                                                        }
                                                        on_done(window, cx);
                                                    });
                                                })
                                                .detach();
                                        },
                                        window,
                                        cx,
                                    );
                                }),
                        ),
                ),
        );
    }

    Some(stack.into_any_element())
}
