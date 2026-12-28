//! The Update Center: every instance's pending Aurora Client and Ephemera updates in one plan, reviewed before any
//! file changes, then applied one instance at a time through the same transactional path as a single update
//! (`aurora_mods`). Instances on the same release share one verified JAR through the `JarCache`.

use std::sync::Arc;

use aurora::{
    Product, conflicts,
    update_center::{self, BatchItem, InstancePlan, PlanStatus, ProductPlan},
};
use bridge::{
    instance::{ContentFolder, InstanceContentID, InstanceID},
    message::{
        AuroraConflictResolution, AuroraModConflict, AuroraProduct, MessageToFrontend, UpdateCenterApplyResult,
        UpdateCenterInstancePlan, UpdateCenterPlan, UpdateCenterProductPlan, UpdateCenterStatus,
    },
    modal_action::{ModalAction, ProgressTrackerFinishType},
};
use schema::loader::Loader;

use crate::{
    BackendState,
    fs::FolderChanges,
    instance::Instance,
    mod_metadata::{ContentUpdateAction, ContentUpdateKey},
};

/// The bridge details the aurora plan doesn't carry.
struct ProductDetail {
    sha256: Option<Arc<str>>,
    size_bytes: Option<u64>,
    conflicts: Vec<AuroraModConflict>,
}

fn product_of(product: Product) -> AuroraProduct {
    match product {
        Product::Client => AuroraProduct::Client,
        Product::Ephemera => AuroraProduct::Ephemera,
    }
}

fn to_bridge_status(status: PlanStatus) -> UpdateCenterStatus {
    match status {
        PlanStatus::UpToDate => UpdateCenterStatus::UpToDate,
        PlanStatus::Pending => UpdateCenterStatus::Pending,
        PlanStatus::Blocked(reason) => UpdateCenterStatus::Blocked(Arc::from(reason.message())),
        PlanStatus::CheckFailed => UpdateCenterStatus::CheckFailed,
    }
}

fn parse_sha256(hex_digest: &str) -> Option<[u8; 32]> {
    let mut digest = [0u8; 32];
    hex::decode_to_slice(hex_digest, &mut digest).ok().map(|()| digest)
}

/// Maps each selected `(instance, product)` to that product's content in the instance's current plan.
pub(crate) fn resolve_selection(
    plans: &[InstancePlan<InstanceID, InstanceContentID>],
    items: &[(InstanceID, AuroraProduct)],
) -> Vec<(InstanceID, InstanceContentID)> {
    items
        .iter()
        .filter_map(|(id, product)| {
            let plan = plans.iter().find(|plan| plan.id == *id)?;
            // Prefer the copy with an update when a product is installed twice.
            let found = plan
                .products
                .iter()
                .filter(|planned| product_of(planned.product) == *product)
                .min_by_key(|planned| !planned.is_pending())?;
            Some((*id, found.content_id))
        })
        .collect()
}

/// Turns the selection into the batch's `(instance, content)` pairs in apply order.
pub(crate) fn order_selection(
    plans: &[InstancePlan<InstanceID, InstanceContentID>],
    items: &[(InstanceID, InstanceContentID)],
) -> Vec<BatchItem<InstanceID, InstanceContentID>> {
    let instances: Vec<InstanceID> = items.iter().map(|(instance, _)| *instance).collect();
    update_center::batch_items(plans, &instances)
        .into_iter()
        .filter(|item| items.contains(&(item.instance, item.content_id)))
        .collect()
}

impl BackendState {
    /// Checks one instance and returns its plan, or `None` when it has no Aurora-managed mods. Each found update is
    /// stored like the per-instance update check stores it, so the batch applies exactly what was reviewed.
    async fn plan_instance(
        self: &Arc<Self>,
        id: InstanceID,
    ) -> Option<(
        InstancePlan<InstanceID, InstanceContentID>,
        Arc<str>,
        Vec<ProductDetail>,
        Vec<AuroraModConflict>,
    )> {
        let (name, loader, minecraft, running, busy, mods_dir) = {
            let benchmarking = self.benchmarking.lock().contains(&id);
            let mut state = self.instance_state.write();
            let instance = state.instances.get_mut(id)?;
            let configuration = instance.configuration.get();
            (
                instance.name.to_string(),
                configuration.loader,
                configuration.minecraft_version,
                instance.is_running_or_launching(),
                benchmarking,
                instance.dot_minecraft_path.join("mods"),
            )
        };
        if loader != Loader::Fabric {
            return None;
        }
        let content = Instance::load_content(self.clone(), id, ContentFolder::Mods).await?;
        let managed: Vec<_> = content
            .iter()
            .filter_map(|summary| {
                let product = summary.content_summary.id.as_deref().and_then(Product::from_mod_id)?;
                Some((product, summary.clone()))
            })
            .collect();
        if managed.is_empty() {
            return None;
        }
        let fabric_api: Option<Arc<str>> = content
            .iter()
            .find(|summary| summary.enabled && summary.content_summary.id.as_deref() == Some("fabric-api"))
            .map(|summary| summary.content_summary.version_str.clone());

        let mut products = Vec::new();
        let mut details = Vec::new();
        for (product, summary) in managed {
            let installed = &summary.content_summary.version_str;
            let current_version = installed.strip_prefix('v').unwrap_or(installed).to_owned();
            let action = self.check_aurora_update(product, installed, minecraft, fabric_api.as_deref()).await;
            let key = ContentUpdateKey {
                hash: summary.content_summary.hash,
                loader,
                version: minecraft,
            };
            let pending = match &action {
                ContentUpdateAction::Aurora(update) => Some(update.clone()),
                _ => None,
            };
            let check_failed = matches!(action, ContentUpdateAction::ErrorNotFound);
            self.mod_metadata_manager.updates.write().insert(key, action);

            let mut plan = ProductPlan {
                product,
                content_id: summary.id,
                current_version,
                target_version: None,
                target_sha256: None,
                fabric_loader_upgrade: None,
                conflicts: Vec::new(),
                error: check_failed.then(|| format!("Could not check {} for updates.", product.display_name())),
            };
            let mut detail = ProductDetail {
                sha256: None,
                size_bytes: None,
                conflicts: Vec::new(),
            };
            if let Some(update) = pending {
                plan.target_version = Some(update.version.clone());
                plan.target_sha256 = Some(update.asset.sha256);
                detail.sha256 = Some(Arc::from(hex::encode(update.asset.sha256)));
                detail.size_bytes = Some(update.asset.size);
                // The full review needs a stopped instance; a running one still shows its pending version.
                if !running {
                    match self.preview_aurora_update(id, summary.id).await {
                        Ok(review) => {
                            plan.target_sha256 = parse_sha256(&review.sha256).or(plan.target_sha256);
                            plan.fabric_loader_upgrade = review
                                .fabric_loader_upgrade
                                .as_ref()
                                .map(|(from, to)| (from.to_string(), to.to_string()));
                            plan.conflicts =
                                review.conflicts.iter().map(|conflict| conflict.display_name.to_string()).collect();
                            detail.sha256 = Some(review.sha256.clone());
                            detail.size_bytes = Some(review.size_bytes);
                            detail.conflicts = review.conflicts;
                        },
                        Err(error) => plan.error = Some(error),
                    }
                }
            }
            products.push(plan);
            details.push(detail);
        }

        let renderer_conflicts: Vec<AuroraModConflict> = self.gameplay.run_file_work(move |_| {
            conflicts::conflicting_renderer_mods(&conflicts::scan_mods_dir(&mods_dir))
        })
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|conflict| AuroraModConflict {
            file_name: Arc::from(conflict.file_name.as_str()),
            mod_id: Arc::from(conflict.mod_id.as_str()),
            display_name: Arc::from(conflict.display_name.as_str()),
            reason: Arc::from(conflict.reason.as_str()),
            is_renderer_conflict: true,
            is_declared_break: false,
        })
        .collect();

        if let Some(instance) = self.instance_state.write().instances.get_mut(id) {
            instance.mark_content_dirty(self, ContentFolder::Mods, FolderChanges::all_dirty(), true);
        }
        let plan = InstancePlan {
            id,
            name,
            running,
            busy,
            products,
            renderer_conflicts: renderer_conflicts.iter().map(|conflict| conflict.display_name.to_string()).collect(),
        };
        Some((plan, Arc::from(minecraft.as_str()), details, renderer_conflicts))
    }

    /// Checks every instance without changing any files.
    pub async fn plan_aurora_updates(self: &Arc<Self>) -> UpdateCenterPlan {
        let ids: Vec<InstanceID> = self.instance_state.read().instances.iter().map(|instance| instance.id).collect();
        let mut planned = Vec::new();
        for id in ids {
            if let Some(entry) = self.plan_instance(id).await {
                planned.push(entry);
            }
        }
        let mut plans: Vec<InstancePlan<InstanceID, InstanceContentID>> =
            planned.iter().map(|(plan, ..)| plan.clone()).collect();
        update_center::sort_plans(&mut plans);

        let instances = plans
            .iter()
            .filter_map(|plan| {
                let (_, minecraft, details, renderer_conflicts) =
                    planned.iter().find(|(entry, ..)| entry.id == plan.id)?;
                let products = plan
                    .products
                    .iter()
                    .zip(details)
                    .map(|(product, detail)| UpdateCenterProductPlan {
                        product: product_of(product.product),
                        content_id: product.content_id,
                        current_version: Arc::from(product.current_version.as_str()),
                        target_version: product.target_version.as_deref().map(Arc::from),
                        sha256: detail.sha256.clone(),
                        size_bytes: detail.size_bytes,
                        fabric_loader_upgrade: product
                            .fabric_loader_upgrade
                            .as_ref()
                            .map(|(from, to)| (Arc::from(from.as_str()), Arc::from(to.as_str()))),
                        conflicts: detail.conflicts.clone(),
                        error: product.error.as_deref().map(Arc::from),
                    })
                    .collect();
                Some(UpdateCenterInstancePlan {
                    id: plan.id,
                    name: Arc::from(plan.name.as_str()),
                    minecraft_version: minecraft.clone(),
                    status: to_bridge_status(plan.status()),
                    products,
                    renderer_conflicts: renderer_conflicts.clone(),
                })
            })
            .collect();
        UpdateCenterPlan { instances }
    }

    /// Applies the selected updates in order. Each update is its own transaction with rollback; one failure never
    /// stops the others. The selection is re-planned first so nothing that changed since the review is applied.
    ///
    /// The selection names products, not content IDs: every check reloads the mods folder, which renumbers its
    /// content, so IDs from the review are stale by the time it is applied.
    pub async fn apply_aurora_update_batch(
        self: &Arc<Self>,
        items: Vec<(InstanceID, AuroraProduct)>,
        conflict_resolution: AuroraConflictResolution,
        modal_action: ModalAction,
    ) -> Vec<UpdateCenterApplyResult> {
        let mut plans = Vec::new();
        let mut instance_ids: Vec<InstanceID> = Vec::new();
        for (id, _) in &items {
            if !instance_ids.contains(id) {
                instance_ids.push(*id);
            }
        }
        let checking = modal_action.push_download_tracker("Checking selected updates".into());
        checking.set_total(instance_ids.len());
        for id in instance_ids {
            let Some(review) = modal_action.cancellable_download(self.plan_instance(id)).await else {
                break;
            };
            if let Some((plan, ..)) = review {
                plans.push(plan);
            }
            checking.add_count(1);
        }
        checking.set_finished(ProgressTrackerFinishType::Fast);
        let selection = resolve_selection(&plans, &items);
        let batch = order_selection(&plans, &selection);
        let mut results = Vec::with_capacity(items.len());
        for (id, product) in &items {
            if !batch.iter().any(|item| item.instance == *id && product_of(item.product) == *product) {
                let plan = plans.iter().find(|plan| plan.id == *id);
                let reason = match plan.map(InstancePlan::status) {
                    _ if modal_action.has_requested_cancel() => "Cancelled before this update started.",
                    Some(PlanStatus::Blocked(reason)) => reason.message(),
                    Some(PlanStatus::UpToDate) => "Already up to date.",
                    _ => "The update is no longer available. Refresh the Update Center.",
                };
                results.push(UpdateCenterApplyResult {
                    id: *id,
                    instance_name: Arc::from(plan.map_or("", |plan| plan.name.as_str())),
                    product: *product,
                    result: Err(Arc::from(reason)),
                });
            }
        }

        let tracker = modal_action.push_tracker(Arc::from("Updating instances"));
        tracker.set_total(batch.len());
        for item in batch {
            let name = plans
                .iter()
                .find(|plan| plan.id == item.instance)
                .map_or("", |plan| plan.name.as_str())
                .to_owned();
            let step = modal_action.push_tracker(Arc::from(format!("{name}: {}", item.product.display_name())));
            let result = if modal_action.has_requested_cancel() {
                Err("Cancelled before this update started.".to_owned())
            } else if self.benchmarking.lock().contains(&item.instance) {
                Err("A benchmark is running on this instance.".to_owned())
            } else {
                // An earlier update in the batch may have reloaded this instance's mods folder.
                match self.pending_aurora_content(item.instance, item.product).await {
                    Some(content_id) => {
                        self.try_apply_aurora_update_inner(
                            item.instance,
                            content_id,
                            crate::aurora_mods::UpdatePolicy::Reviewed(conflict_resolution),
                            &modal_action,
                        )
                        .await
                    },
                    None => Err("The update is no longer available. Refresh the Update Center.".to_owned()),
                }
            };
            step.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));
            tracker.add_count(1);
            results.push(UpdateCenterApplyResult {
                id: item.instance,
                instance_name: Arc::from(name.as_str()),
                product: product_of(item.product),
                result: result
                    .map(|()| Arc::from(format!("Updated {}.", item.product.display_name())))
                    .map_err(|error| Arc::from(error.as_str())),
            });
        }
        let failed = results.iter().any(|result| result.result.is_err());
        tracker.set_finished(ProgressTrackerFinishType::from_err(failed));
        modal_action.set_finished();
        self.send.send(MessageToFrontend::Refresh);
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_the_bridge() {
        assert_eq!(to_bridge_status(PlanStatus::Pending), UpdateCenterStatus::Pending);
        assert_eq!(to_bridge_status(PlanStatus::UpToDate), UpdateCenterStatus::UpToDate);
        assert_eq!(to_bridge_status(PlanStatus::CheckFailed), UpdateCenterStatus::CheckFailed);
        assert!(matches!(
            to_bridge_status(PlanStatus::Blocked(update_center::BlockReason::Running)),
            UpdateCenterStatus::Blocked(reason) if reason.contains("Close Minecraft")
        ));
        assert_eq!(product_of(Product::Ephemera), AuroraProduct::Ephemera);
        assert_eq!(parse_sha256(&"ab".repeat(32)), Some([0xab; 32]));
        assert_eq!(parse_sha256("zz"), None);
    }

    #[test]
    fn batch_selection_keeps_only_reviewed_pending_items_in_apply_order() {
        let instance = |index| InstanceID { index, generation: 0 };
        let content = |index| InstanceContentID { index, generation: 0 };
        let product = |product, id, target: Option<&str>| ProductPlan {
            product,
            content_id: content(id),
            current_version: "1.0.0".into(),
            target_version: target.map(str::to_owned),
            target_sha256: target.map(|_| [1; 32]),
            fabric_loader_upgrade: None,
            conflicts: Vec::new(),
            error: None,
        };
        let plan = |id, running, products| InstancePlan {
            id: instance(id),
            name: format!("Instance {id}"),
            running,
            busy: false,
            products,
            renderer_conflicts: Vec::new(),
        };
        let plans = vec![
            plan(
                1,
                false,
                vec![
                    product(Product::Ephemera, 11, Some("2.0")),
                    product(Product::Client, 10, Some("2.0")),
                ],
            ),
            plan(2, true, vec![product(Product::Client, 20, Some("2.0"))]),
            plan(3, false, vec![product(Product::Client, 30, None)]),
        ];
        // Ephemera on instance 1 was deselected; instance 2 is running; instance 3 is current; 4 is unknown.
        let selection = [
            (instance(1), content(10)),
            (instance(2), content(20)),
            (instance(3), content(30)),
            (instance(4), content(40)),
        ];
        let batch = order_selection(&plans, &selection);
        assert_eq!(batch.len(), 1);
        assert_eq!(
            (batch[0].instance, batch[0].content_id, batch[0].product),
            (instance(1), content(10), Product::Client)
        );

        let both = [(instance(1), content(11)), (instance(1), content(10))];
        let order: Vec<_> = order_selection(&plans, &both).into_iter().map(|item| item.product).collect();
        assert_eq!(order, vec![Product::Client, Product::Ephemera]);

        // The selection names products, so it still resolves after a reload renumbers the content.
        let selection = [
            (instance(1), AuroraProduct::Ephemera),
            (instance(1), AuroraProduct::Client),
            (instance(3), AuroraProduct::Client),
            (instance(3), AuroraProduct::Ephemera),
            (instance(4), AuroraProduct::Client),
        ];
        assert_eq!(
            resolve_selection(&plans, &selection),
            vec![
                (instance(1), content(11)),
                (instance(1), content(10)),
                (instance(3), content(30)),
            ]
        );
        let batch = order_selection(&plans, &resolve_selection(&plans, &selection));
        assert_eq!(
            batch.iter().map(|item| (item.content_id, item.product)).collect::<Vec<_>>(),
            vec![(content(10), Product::Client), (content(11), Product::Ephemera)]
        );
    }
}
