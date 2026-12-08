//! The Update Center's plan: pending Aurora Client and Ephemera updates across every instance, checked before any
//! file changes, and the order a batch applies them in.
//!
//! The launcher builds one [`InstancePlan`] per instance from its existing per-instance update review. This module
//! decides what can be selected, filters a selection down to what may run, orders the batch so each instance is
//! updated in one go (Aurora Client before Ephemera, since a Client update can raise the Fabric Loader), counts the
//! distinct downloads the batch shares, and summarizes the results.

use std::collections::{BTreeSet, HashSet};
use std::hash::Hash;

use crate::Product;

/// One managed mod's planned update on one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductPlan<C> {
    pub product: Product,
    pub content_id: C,
    pub current_version: String,
    /// `None` when the installed version is the newest compatible release.
    pub target_version: Option<String>,
    /// SHA-256 of the verified target JAR, shared between instances that need the same release.
    pub target_sha256: Option<[u8; 32]>,
    pub fabric_loader_upgrade: Option<(String, String)>,
    /// Mods the update conflicts with (renderer mods and declared `breaks`).
    pub conflicts: Vec<String>,
    /// Why the update could not be checked or reviewed.
    pub error: Option<String>,
}

impl<C> ProductPlan<C> {
    pub fn is_pending(&self) -> bool {
        self.target_version.is_some() && self.error.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstancePlan<I, C> {
    pub id: I,
    pub name: String,
    pub running: bool,
    /// Another operation (a benchmark, a restore) owns the instance.
    pub busy: bool,
    pub products: Vec<ProductPlan<C>>,
    /// Enabled renderer mods (Sodium, Iris, VulkanMod, Nvidium) in the instance right now.
    pub renderer_conflicts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    UpToDate,
    Pending,
    /// Pending, but it can't be applied right now.
    Blocked(BlockReason),
    /// Nothing is pending and at least one check failed.
    CheckFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockReason {
    Running,
    Busy,
}

impl BlockReason {
    pub const fn message(self) -> &'static str {
        match self {
            BlockReason::Running => "Close Minecraft to update this instance.",
            BlockReason::Busy => "Another operation is using this instance.",
        }
    }
}

impl<I, C> InstancePlan<I, C> {
    pub fn status(&self) -> PlanStatus {
        let pending = self.products.iter().any(ProductPlan::is_pending);
        if pending {
            if self.running {
                PlanStatus::Blocked(BlockReason::Running)
            } else if self.busy {
                PlanStatus::Blocked(BlockReason::Busy)
            } else {
                PlanStatus::Pending
            }
        } else if self.products.iter().any(|product| product.error.is_some()) {
            PlanStatus::CheckFailed
        } else {
            PlanStatus::UpToDate
        }
    }

    pub fn is_selectable(&self) -> bool {
        self.status() == PlanStatus::Pending
    }

    /// Every conflict the instance's updates would meet, deduplicated, renderer mods first.
    pub fn all_conflicts(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.renderer_conflicts
            .iter()
            .chain(self.products.iter().flat_map(|product| product.conflicts.iter()))
            .filter(|name| seen.insert(name.as_str()))
            .cloned()
            .collect()
    }
}

/// Sorts plans so instances with pending updates come first, then by name.
pub fn sort_plans<I, C>(plans: &mut [InstancePlan<I, C>]) {
    let rank = |status: PlanStatus| match status {
        PlanStatus::Pending => 0,
        PlanStatus::Blocked(_) => 1,
        PlanStatus::CheckFailed => 2,
        PlanStatus::UpToDate => 3,
    };
    plans.sort_by(|a, b| {
        rank(a.status())
            .cmp(&rank(b.status()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// The instances selected by default: every selectable one.
pub fn default_selection<I: Clone, C>(plans: &[InstancePlan<I, C>]) -> Vec<I> {
    plans.iter().filter(|plan| plan.is_selectable()).map(|plan| plan.id.clone()).collect()
}

/// One update the batch applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchItem<I, C> {
    pub instance: I,
    pub content_id: C,
    pub product: Product,
}

/// Turns the user's selection into the batch: only selectable instances, each instance's pending updates together,
/// Aurora Client before Ephemera, in plan order. Selected ids that are unknown or blocked are dropped.
pub fn batch_items<I: Clone + Eq + Hash, C: Clone>(
    plans: &[InstancePlan<I, C>],
    selected: &[I],
) -> Vec<BatchItem<I, C>> {
    let selected: HashSet<&I> = selected.iter().collect();
    let mut items = Vec::new();
    for plan in plans.iter().filter(|plan| selected.contains(&plan.id) && plan.is_selectable()) {
        let mut products: Vec<&ProductPlan<C>> = plan.products.iter().filter(|product| product.is_pending()).collect();
        products.sort_by_key(|product| product.product != Product::Client);
        items.extend(products.into_iter().map(|product| BatchItem {
            instance: plan.id.clone(),
            content_id: product.content_id.clone(),
            product: product.product,
        }));
    }
    items
}

/// Distinct verified JARs the selected updates need; instances on the same release share one download.
pub fn distinct_downloads<I: Eq + Hash, C>(plans: &[InstancePlan<I, C>], selected: &[I]) -> usize {
    let selected: HashSet<&I> = selected.iter().collect();
    plans
        .iter()
        .filter(|plan| selected.contains(&plan.id) && plan.is_selectable())
        .flat_map(|plan| plan.products.iter().filter(|product| product.is_pending()))
        .filter_map(|product| product.target_sha256)
        .collect::<BTreeSet<_>>()
        .len()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchSummary {
    pub succeeded: usize,
    pub failed: usize,
    pub instances_updated: usize,
    pub instances_failed: usize,
}

/// Counts results; an instance counts as failed when any of its updates failed.
pub fn summarize<I: Clone + Eq + Hash, E>(results: &[(I, Result<(), E>)]) -> BatchSummary {
    let mut summary = BatchSummary::default();
    let mut failed_instances = HashSet::new();
    let mut instances = HashSet::new();
    for (instance, result) in results {
        instances.insert(instance.clone());
        match result {
            Ok(()) => summary.succeeded += 1,
            Err(_) => {
                summary.failed += 1;
                failed_instances.insert(instance.clone());
            },
        }
    }
    summary.instances_failed = failed_instances.len();
    summary.instances_updated = instances.len() - failed_instances.len();
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn product(product: Product, content: u32, target: Option<&str>, sha: u8) -> ProductPlan<u32> {
        ProductPlan {
            product,
            content_id: content,
            current_version: "1.0.0".into(),
            target_version: target.map(str::to_owned),
            target_sha256: target.map(|_| [sha; 32]),
            fabric_loader_upgrade: None,
            conflicts: Vec::new(),
            error: None,
        }
    }

    fn plan(id: u32, name: &str, products: Vec<ProductPlan<u32>>) -> InstancePlan<u32, u32> {
        InstancePlan {
            id,
            name: name.into(),
            running: false,
            busy: false,
            products,
            renderer_conflicts: Vec::new(),
        }
    }

    fn sample() -> Vec<InstancePlan<u32, u32>> {
        let mut running = plan(3, "Running", vec![product(Product::Client, 30, Some("1.2.0"), 1)]);
        running.running = true;
        let mut failed = plan(4, "Offline", vec![product(Product::Client, 40, None, 0)]);
        failed.products[0].error = Some("GitHub could not be reached".into());
        let mut busy = plan(6, "Benchmarking", vec![product(Product::Ephemera, 60, Some("0.9.0"), 2)]);
        busy.busy = true;
        vec![
            plan(5, "Current", vec![product(Product::Client, 50, None, 0)]),
            plan(
                1,
                "survival",
                vec![
                    product(Product::Ephemera, 11, Some("0.9.0"), 2),
                    product(Product::Client, 10, Some("1.2.0"), 1),
                ],
            ),
            running,
            failed,
            plan(2, "Creative", vec![product(Product::Client, 20, Some("1.2.0"), 1)]),
            busy,
        ]
    }

    #[test]
    fn statuses_and_sorting_put_actionable_instances_first() {
        let mut plans = sample();
        sort_plans(&mut plans);
        let order: Vec<(u32, PlanStatus)> = plans.iter().map(|plan| (plan.id, plan.status())).collect();
        assert_eq!(
            order,
            vec![
                (2, PlanStatus::Pending),
                (1, PlanStatus::Pending),
                (6, PlanStatus::Blocked(BlockReason::Busy)),
                (3, PlanStatus::Blocked(BlockReason::Running)),
                (4, PlanStatus::CheckFailed),
                (5, PlanStatus::UpToDate),
            ]
        );
        assert_eq!(default_selection(&plans), vec![2, 1]);
    }

    #[test]
    fn batch_filters_blocked_and_unknown_and_orders_client_first() {
        let plans = sample();
        let items = batch_items(&plans, &[1, 2, 3, 4, 5, 6, 99]);
        let order: Vec<(u32, u32, Product)> =
            items.iter().map(|item| (item.instance, item.content_id, item.product)).collect();
        assert_eq!(
            order,
            vec![
                (1, 10, Product::Client),
                (1, 11, Product::Ephemera),
                (2, 20, Product::Client)
            ]
        );
        assert!(batch_items(&plans, &[]).is_empty());
        assert!(batch_items(&plans, &[3, 6]).is_empty());
    }

    #[test]
    fn instances_on_the_same_release_share_one_download() {
        let plans = sample();
        // Instance 1 needs Client and Ephemera; instance 2 needs the same Client JAR.
        assert_eq!(distinct_downloads(&plans, &[1, 2]), 2);
        assert_eq!(distinct_downloads(&plans, &[2]), 1);
        // The running instance's Client is the same JAR, but it isn't applied.
        assert_eq!(distinct_downloads(&plans, &[2, 3]), 1);
    }

    #[test]
    fn conflicts_are_merged_without_duplicates() {
        let mut plan = plan(1, "x", vec![product(Product::Ephemera, 1, Some("2"), 1)]);
        plan.renderer_conflicts = vec!["Sodium".into(), "Iris".into()];
        plan.products[0].conflicts = vec!["Sodium".into(), "Nvidium".into()];
        assert_eq!(plan.all_conflicts(), vec!["Sodium", "Iris", "Nvidium"]);
    }

    #[test]
    fn summary_counts_updates_and_instances() {
        let results: Vec<(u32, Result<(), String>)> =
            vec![(1, Ok(())), (1, Err("disk full".into())), (2, Ok(())), (3, Ok(()))];
        assert_eq!(
            summarize(&results),
            BatchSummary {
                succeeded: 3,
                failed: 1,
                instances_updated: 2,
                instances_failed: 1,
            }
        );
        assert_eq!(summarize::<u32, String>(&[]), BatchSummary::default());
    }
}
