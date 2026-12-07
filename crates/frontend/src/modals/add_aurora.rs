use std::sync::Arc;

use bridge::{
    handle::BackendHandle,
    instance::InstanceID,
    message::{
        AuroraAddPreview, AuroraConflictResolution, AuroraInstanceStatus, AuroraModConflict, AuroraProduct,
        MessageToBackend,
    },
    modal_action::ModalAction,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    dialog::Dialog,
    h_flex,
    spinner::Spinner,
    v_flex,
};

use crate::{
    aurora_ui::{
        components,
        tokens::{SPACE_1, SPACE_2, SPACE_3},
    },
    component::error_alert::ErrorAlert,
};

fn product_name(product: AuroraProduct) -> &'static str {
    match product {
        AuroraProduct::Client => t::aurora::client_name(),
        AuroraProduct::Ephemera => t::aurora::ephemera_name(),
    }
}

fn join_conflict_names(conflicts: &[AuroraModConflict]) -> String {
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
                    cx.notify();
                },
                Err(_) => {
                    this.state = PreviewState::Error("The backend did not respond.".into());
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

                let mut list = components::well(cx).flex().flex_col().p(SPACE_2).gap(SPACE_2);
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
                                backend_disable.send(MessageToBackend::SetModsEnabledByFilename {
                                    id: instance_id,
                                    file_names: conflict_files.clone(),
                                    enabled: false,
                                });
                                backend_disable.send(MessageToBackend::SetModsEnabledByFilename {
                                    id: instance_id,
                                    file_names: vec![ephemera_disable.clone()],
                                    enabled: true,
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

/// Renders compact inline warning banners for any active Ephemera renderer conflicts or Aurora Client `breaks`
/// conflicts, with one-click disable actions.
pub fn render_conflict_banners(
    instance_id: InstanceID,
    status: &AuroraInstanceStatus,
    backend_handle: &BackendHandle,
    cx: &App,
) -> Option<AnyElement> {
    if status.active_ephemera_conflicts.is_empty() && status.active_client_breaks.is_empty() {
        return None;
    }

    let warning_color = cx.theme().warning;
    let muted = cx.theme().muted_foreground;
    let mut stack = v_flex().gap(SPACE_2).w_full();

    if !status.active_ephemera_conflicts.is_empty() {
        let names = join_conflict_names(&status.active_ephemera_conflicts);
        let conflict_files: Vec<Arc<str>> =
            status.active_ephemera_conflicts.iter().map(|c| c.file_name.clone()).collect();
        let ephemera_file = status.ephemera_installed.as_ref().filter(|m| m.enabled).map(|m| m.file_name.clone());

        let mut actions = h_flex().gap(SPACE_2).flex_none().child(
            Button::new("disable_ephemera_conflicts")
                .small()
                .compact()
                .primary()
                .label(t::aurora::disable_conflicting())
                .on_click({
                    let backend = backend_handle.clone();
                    move |_, _, _| {
                        backend.send(MessageToBackend::SetModsEnabledByFilename {
                            id: instance_id,
                            file_names: conflict_files.clone(),
                            enabled: false,
                        });
                    }
                }),
        );
        if let Some(ephemera_file) = ephemera_file {
            actions = actions.child(
                Button::new("disable_ephemera")
                    .small()
                    .compact()
                    .label(t::aurora::disable_ephemera())
                    .on_click({
                        let backend = backend_handle.clone();
                        move |_, _, _| {
                            backend.send(MessageToBackend::SetModsEnabledByFilename {
                                id: instance_id,
                                file_names: vec![ephemera_file.clone()],
                                enabled: false,
                            });
                        }
                    }),
            );
        }

        stack = stack.child(
            h_flex()
                .w_full()
                .px(SPACE_3)
                .py(SPACE_2)
                .gap(SPACE_2)
                .items_center()
                .border_1()
                .border_color(warning_color.opacity(0.6))
                .bg(warning_color.opacity(0.10))
                .child(div().flex_1().text_sm().child(t::aurora::active_ephemera_conflict(&names)))
                .child(actions),
        );
    }

    if !status.active_client_breaks.is_empty() {
        let names = join_conflict_names(&status.active_client_breaks);
        let detail = status
            .active_client_breaks
            .iter()
            .map(|c| c.reason.as_ref())
            .collect::<Vec<_>>()
            .join("; ");
        let conflict_files: Vec<Arc<str>> = status.active_client_breaks.iter().map(|c| c.file_name.clone()).collect();

        stack = stack.child(
            h_flex()
                .w_full()
                .px(SPACE_3)
                .py(SPACE_2)
                .gap(SPACE_2)
                .items_center()
                .border_1()
                .border_color(warning_color.opacity(0.6))
                .bg(warning_color.opacity(0.10))
                .child(
                    v_flex()
                        .flex_1()
                        .gap(SPACE_1)
                        .child(div().text_sm().child(t::aurora::active_client_breaks(&names)))
                        .child(div().text_xs().text_color(muted).child(detail)),
                )
                .child(
                    Button::new("disable_client_breaks")
                        .small()
                        .compact()
                        .primary()
                        .label(t::aurora::disable_conflicting())
                        .on_click({
                            let backend = backend_handle.clone();
                            move |_, _, _| {
                                backend.send(MessageToBackend::SetModsEnabledByFilename {
                                    id: instance_id,
                                    file_names: conflict_files.clone(),
                                    enabled: false,
                                });
                            }
                        }),
                ),
        );
    }

    Some(stack.into_any_element())
}
