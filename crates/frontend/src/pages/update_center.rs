//! Update Center: pending Aurora Client and Ephemera updates across every instance. The backend reviews each update
//! (versions, Fabric Loader change, conflicts) without changing files; nothing is written until the user applies the
//! instances they selected. Each update then runs through the same transactional path as a single update.

use bridge::{
    instance::InstanceID,
    message::{
        AuroraConflictResolution, AuroraProduct, MessageToBackend, UpdateCenterApplyResult, UpdateCenterInstancePlan,
        UpdateCenterPlan, UpdateCenterStatus,
    },
    modal_action::ModalAction,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    spinner::Spinner,
    v_flex,
};
use rustc_hash::FxHashSet;

use crate::{
    aurora_ui::{components, tokens::*},
    entity::DataEntities,
    icon::PandoraIcon,
    pages::page::Page,
    readiness::push_action_error,
};

pub struct UpdateCenterPage {
    data: DataEntities,
    plan: Option<UpdateCenterPlan>,
    loading: bool,
    applying: bool,
    selected: FxHashSet<InstanceID>,
    disable_conflicts: bool,
    results: Option<Vec<UpdateCenterApplyResult>>,
    error: Option<SharedString>,
    _task: Task<()>,
}

fn product_name(product: AuroraProduct) -> &'static str {
    match product {
        AuroraProduct::Client => "Aurora Client",
        AuroraProduct::Ephemera => "Ephemera",
    }
}

/// The pending, reviewed updates of the selected instances, in the order the backend applies them.
fn selected_items(plan: &UpdateCenterPlan, selected: &FxHashSet<InstanceID>) -> Vec<(InstanceID, AuroraProduct)> {
    plan.instances
        .iter()
        .filter(|instance| selected.contains(&instance.id) && instance.status == UpdateCenterStatus::Pending)
        .flat_map(|instance| {
            instance
                .products
                .iter()
                .filter(|product| product.target_version.is_some() && product.error.is_none())
                .map(move |product| (instance.id, product.product))
        })
        .collect()
}

/// Distinct verified JARs the selection needs; instances on the same release share one download.
fn shared_downloads(plan: &UpdateCenterPlan, selected: &FxHashSet<InstanceID>) -> usize {
    let digests: FxHashSet<&str> = plan
        .instances
        .iter()
        .filter(|instance| selected.contains(&instance.id) && instance.status == UpdateCenterStatus::Pending)
        .flat_map(|instance| instance.products.iter())
        .filter(|product| product.target_version.is_some() && product.error.is_none())
        .filter_map(|product| product.sha256.as_deref())
        .collect();
    digests.len()
}

impl UpdateCenterPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            data: data.clone(),
            plan: None,
            loading: false,
            applying: false,
            selected: FxHashSet::default(),
            disable_conflicts: true,
            results: None,
            error: None,
            _task: Task::ready(()),
        };
        page.refresh(window, cx);
        page
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.applying {
            return;
        }
        self.loading = true;
        self.error = None;
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::PlanAuroraUpdates { channel: tx });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.loading = false;
                match received {
                    Ok(plan) => {
                        this.selected = plan
                            .instances
                            .iter()
                            .filter(|instance| instance.status == UpdateCenterStatus::Pending)
                            .map(|instance| instance.id)
                            .collect();
                        this.plan = Some(plan);
                    },
                    Err(_) => {
                        this.error = Some(t::aurora::launcher_no_response().into());
                        push_action_error(t::aurora::launcher_no_response(), window, cx);
                    },
                }
                cx.notify();
            });
        });
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = &self.plan else {
            return;
        };
        let items = selected_items(plan, &self.selected);
        if items.is_empty() || self.applying {
            return;
        }
        self.applying = true;
        self.results = None;
        cx.notify();
        let modal_action = ModalAction::default();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::ApplyAuroraUpdateBatch {
            items,
            conflict_resolution: if self.disable_conflicts {
                AuroraConflictResolution::DisableConflicts
            } else {
                AuroraConflictResolution::KeepConflicts
            },
            modal_action: modal_action.clone(),
            channel: tx,
        });
        crate::modals::generic::show_modal(
            window,
            cx,
            t::aurora::update_center_applying().into(),
            t::aurora::update_center_apply_error().into(),
            modal_action,
        );
        self._task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.applying = false;
                match received {
                    Ok(results) => this.results = Some(results),
                    Err(_) => push_action_error(t::aurora::launcher_no_response(), window, cx),
                }
                this.refresh(window, cx);
            });
        });
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let (count, downloads) = match &self.plan {
            Some(plan) => (selected_items(plan, &self.selected).len(), shared_downloads(plan, &self.selected)),
            None => (0, 0),
        };
        let busy = self.loading || self.applying;
        let refresh = Button::new("update-center-refresh")
            .icon(PandoraIcon::RefreshCcw)
            .label(t::aurora::update_center_check())
            .disabled(busy)
            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx)));
        let apply = Button::new("update-center-apply")
            .primary()
            .icon(PandoraIcon::Download)
            .label(t::aurora::update_center_apply(count))
            .disabled(busy || count == 0)
            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx)));
        let policy = Checkbox::new("update-center-disable-conflicts")
            .checked(self.disable_conflicts)
            .label(t::aurora::update_center_disable_conflicts())
            .disabled(busy)
            .on_click(cx.listener(|this, value, _, cx| {
                this.disable_conflicts = *value;
                cx.notify();
            }));

        components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_3)
            .child(
                h_flex()
                    .gap(SPACE_3)
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(SPACE_1)
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t::aurora::update_center_title()),
                            )
                            .child(div().text_sm().text_color(muted).child(t::aurora::update_center_desc())),
                    )
                    .child(refresh)
                    .child(apply),
            )
            .child(
                h_flex()
                    .gap(SPACE_3)
                    .items_center()
                    .child(policy)
                    .child(div().flex_1())
                    .when(count > 0, |this| {
                        this.child(components::chip(t::aurora::update_center_downloads(downloads), false, cx))
                    }),
            )
    }

    fn instance_card(&self, instance: &UpdateCenterInstancePlan, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let success = theme.success;
        let danger = theme.danger;
        let selectable = instance.status == UpdateCenterStatus::Pending && !self.applying;
        let id = instance.id;
        let status_chip = match &instance.status {
            UpdateCenterStatus::Pending => components::chip(t::aurora::update_center_status_pending(), true, cx),
            UpdateCenterStatus::UpToDate => components::chip(t::aurora::update_center_status_current(), false, cx),
            UpdateCenterStatus::CheckFailed => components::chip(t::aurora::update_center_status_failed(), false, cx),
            UpdateCenterStatus::Blocked(_) => components::chip(t::aurora::update_center_status_blocked(), false, cx),
        };

        let mut rows = v_flex().gap(SPACE_1);
        for product in &instance.products {
            let name = product_name(product.product);
            let line = match (&product.target_version, &product.error) {
                (_, Some(error)) => div().text_color(danger).child(format!("{name}: {error}")),
                (Some(target), None) => div().child(format!("{name}  {} \u{2192} {target}", product.current_version)),
                (None, None) => div()
                    .text_color(muted)
                    .child(t::aurora::update_center_product_current(name, &product.current_version)),
            };
            rows = rows.child(line.text_sm());
            if let Some((from, to)) = &product.fabric_loader_upgrade {
                rows = rows.child(
                    div()
                        .pl(SPACE_3)
                        .text_xs()
                        .text_color(muted)
                        .child(t::aurora::update_center_loader(from, to)),
                );
            }
            if let Some(size) = product.size_bytes.filter(|_| product.target_version.is_some()) {
                rows =
                    rows.child(
                        div().pl(SPACE_3).text_xs().text_color(muted).child(t::aurora::update_center_verified(
                            &format!("{:.1}", size as f64 / (1024.0 * 1024.0)),
                        )),
                    );
            }
        }

        let mut conflicts: Vec<String> = instance
            .renderer_conflicts
            .iter()
            .map(|conflict| conflict.display_name.to_string())
            .collect();
        for product in &instance.products {
            for conflict in &product.conflicts {
                if !conflicts.iter().any(|name| **name == *conflict.display_name) {
                    conflicts.push(conflict.display_name.to_string());
                }
            }
        }

        let mut card = components::card(cx).flex().flex_col().gap(SPACE_2).child(
            h_flex()
                .gap(SPACE_3)
                .items_center()
                .child(
                    Checkbox::new(("update-center-select", id.index))
                        .checked(self.selected.contains(&id))
                        .disabled(!selectable)
                        .on_click(cx.listener(move |this, value, _, cx| {
                            if *value {
                                this.selected.insert(id);
                            } else {
                                this.selected.remove(&id);
                            }
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(instance.name.to_string()),
                )
                .child(components::chip(instance.minecraft_version.to_string(), false, cx))
                .child(status_chip),
        );
        card = card.child(rows);
        if let UpdateCenterStatus::Blocked(reason) = &instance.status {
            card = card.child(div().text_xs().text_color(muted).child(reason.to_string()));
        }
        if !conflicts.is_empty() {
            card = card.child(components::warning_callout(
                PandoraIcon::TriangleAlert,
                t::aurora::update_center_conflicts(&conflicts.join(", ")),
                cx,
            ));
        }
        if let Some(results) = &self.results {
            for result in results.iter().filter(|result| result.id == id) {
                let (icon, color, text) = match &result.result {
                    Ok(message) => (PandoraIcon::CircleCheck, success, message.clone()),
                    Err(error) => (PandoraIcon::CircleX, danger, error.clone()),
                };
                card = card.child(
                    h_flex()
                        .gap(SPACE_2)
                        .items_center()
                        .text_sm()
                        .child(div().text_color(color).child(icon))
                        .child(format!("{}: {text}", product_name(result.product))),
                );
            }
        }
        card.into_any_element()
    }
}

impl Page for UpdateCenterPage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for UpdateCenterPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut content = v_flex().w_full().p(SPACE_3).gap(SPACE_3).child(self.header(cx));

        if let Some(error) = &self.error {
            content = content.child(components::warning_callout(PandoraIcon::TriangleAlert, error.clone(), cx));
        }
        if self.loading {
            content = content.child(
                h_flex()
                    .gap(SPACE_2)
                    .items_center()
                    .justify_center()
                    .p(SPACE_4)
                    .child(Spinner::new().small())
                    .child(div().text_sm().text_color(muted).child(t::aurora::update_center_checking())),
            ).children(crate::settings::download_panel("update-center-limit", cx));
        }
        if let Some(results) = &self.results {
            let failed = results.iter().filter(|result| result.result.is_err()).count();
            let summary = t::aurora::update_center_results(results.len() - failed, failed);
            content = content.child(components::well(cx).p(SPACE_3).text_sm().child(summary));
        }
        match self.plan.clone() {
            Some(plan) if plan.instances.is_empty() && !self.loading => {
                content = content.child(
                    components::well(cx)
                        .p(SPACE_4)
                        .text_sm()
                        .text_color(muted)
                        .child(t::aurora::update_center_empty()),
                );
            },
            Some(plan) => {
                for instance in &plan.instances {
                    content = content.child(self.instance_card(instance, cx));
                }
            },
            None => {},
        }
        content
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bridge::{
        instance::{InstanceContentID, InstanceID},
        message::{
            AuroraProduct, UpdateCenterInstancePlan, UpdateCenterPlan, UpdateCenterProductPlan, UpdateCenterStatus,
        },
    };
    use rustc_hash::FxHashSet;

    use super::{selected_items, shared_downloads};

    fn product(content: usize, target: Option<&str>, sha: &str) -> UpdateCenterProductPlan {
        UpdateCenterProductPlan {
            product: AuroraProduct::Client,
            content_id: InstanceContentID {
                index: content,
                generation: 0,
            },
            current_version: "1.0".into(),
            target_version: target.map(Arc::from),
            sha256: target.map(|_| Arc::from(sha)),
            size_bytes: None,
            fabric_loader_upgrade: None,
            conflicts: Vec::new(),
            error: None,
        }
    }

    fn instance(
        index: usize,
        status: UpdateCenterStatus,
        products: Vec<UpdateCenterProductPlan>,
    ) -> UpdateCenterInstancePlan {
        UpdateCenterInstancePlan {
            id: InstanceID { index, generation: 0 },
            name: format!("Instance {index}").into(),
            minecraft_version: "1.21.4".into(),
            status,
            products,
            renderer_conflicts: Vec::new(),
        }
    }

    #[test]
    fn selection_includes_only_pending_selected_updates_and_counts_shared_downloads() {
        let plan = UpdateCenterPlan {
            instances: vec![
                instance(
                    1,
                    UpdateCenterStatus::Pending,
                    vec![product(10, Some("2.0"), "aa"), product(11, None, "")],
                ),
                instance(2, UpdateCenterStatus::Pending, vec![product(20, Some("2.0"), "aa")]),
                instance(3, UpdateCenterStatus::Blocked("running".into()), vec![product(30, Some("2.0"), "bb")]),
            ],
        };
        let all: FxHashSet<InstanceID> = (1..=3).map(|index| InstanceID { index, generation: 0 }).collect();
        let items = selected_items(&plan, &all);
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|(id, _)| id.index != 3));
        assert_eq!(shared_downloads(&plan, &all), 1);
        assert!(selected_items(&plan, &FxHashSet::default()).is_empty());
    }
}
