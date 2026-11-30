//! The order of a site's steps (plan §6.3):
//!
//! 1. every pass-1 deactivation (switches included), dependents before what
//!    they require;
//! 2. every pass-2 removal;
//! 3. installs;
//! 4. activations in `Requires Plugins` order, each followed by its own
//!    steps (the health check); a cycle blocks the plugins in it.
//!
//! `ownership` checks come last (they are alone in their batch). Within a
//! phase, ties keep item order. Pure: no I/O.

use std::collections::{BTreeMap, BTreeSet};

use super::model::{Action, Phase, Step};
use crate::wp::Slug;

/// What a plugin provides and requires, for ordering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DepInfo {
    /// The slug WordPress knows it by as a dependency
    /// ([`PluginRow::dependency_slug`](crate::wp::PluginRow::dependency_slug);
    /// a package's folder).
    pub(crate) provides: Option<Slug>,
    /// Its `Requires Plugins` slugs.
    pub(crate) requires: Vec<Slug>,
}

/// A site's steps, sequenced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Sequenced {
    /// Every step, in execution order, with guards set.
    pub(crate) steps: Vec<Step>,
    /// Items whose activation has no order (a cycle, or after one), in item
    /// order: their steps are left out, the caller blocks them.
    pub(crate) cycle: Vec<usize>,
    /// Plugins deactivated in item order because they require each other in
    /// a cycle.
    pub(crate) deactivation_cycle: Vec<Slug>,
}

/// Kahn's algorithm over nodes `0..count`: every edge `(before, after)` puts
/// `before` first; among nodes ready together, the lowest index goes first.
///
/// # Arguments
///
/// * `count` - How many nodes
/// * `edges` - `(before, after)` pairs; a self-edge is a cycle
///
/// # Errors
///
/// The nodes that cannot be placed (in a cycle or after one), ascending.
pub(crate) fn topological(
    count: usize,
    edges: &[(usize, usize)],
) -> Result<Vec<usize>, Vec<usize>> {
    let mut indegree = vec![0usize; count];
    let mut next: Vec<Vec<usize>> = vec![Vec::new(); count];
    let unique: BTreeSet<&(usize, usize)> = edges.iter().collect();
    for &(before, after) in unique {
        if let (Some(out), Some(degree)) = (next.get_mut(before), indegree.get_mut(after)) {
            out.push(after);
            *degree += 1;
        }
    }
    let mut ready: BTreeSet<usize> = (0..count)
        .filter(|node| indegree.get(*node) == Some(&0))
        .collect();
    let mut order = Vec::with_capacity(count);
    while let Some(node) = ready.pop_first() {
        order.push(node);
        for &after in next.get(node).into_iter().flatten() {
            if let Some(degree) = indegree.get_mut(after) {
                *degree -= 1;
                if *degree == 0 {
                    ready.insert(after);
                }
            }
        }
    }
    if order.len() == count {
        return Ok(order);
    }
    let placed: BTreeSet<usize> = order.into_iter().collect();
    Err((0..count).filter(|node| !placed.contains(node)).collect())
}

/// Sequence a site's steps.
///
/// # Arguments
///
/// * `steps` - Every step, grouped by item in item order, each item's steps
///   in their own order (guards are recomputed)
/// * `deps` - What each plugin provides and requires; a missing slug has no
///   dependencies
/// * `family` - The family a slug belongs to (an apvm project with several
///   slugs), for pass-2 guards
pub(crate) fn sequence(
    steps: Vec<Step>,
    deps: &BTreeMap<Slug, DepInfo>,
    family: &dyn Fn(&Slug) -> Option<String>,
) -> Sequenced {
    let (activations, cycle) = activation_order(&steps, deps);
    let steps: Vec<Step> = steps
        .into_iter()
        .filter(|step| !cycle.contains(&step.item))
        .collect();
    let (deactivations, deactivation_cycle) = deactivation_order(&steps, deps);
    let mut ordered: Vec<Step> = deactivations
        .into_iter()
        .filter_map(|index| steps.get(index).cloned())
        .collect();
    for phase in [Phase::Remove, Phase::Install] {
        ordered.extend(steps.iter().filter(|s| s.phase == phase).cloned());
    }
    for item in activations.iter().filter(|item| !cycle.contains(item)) {
        let of_item = |s: &&Step| s.phase == Phase::Activate && s.item == *item;
        ordered.extend(steps.iter().filter(of_item).cloned());
    }
    ordered.extend(
        steps
            .iter()
            .filter(|s| s.phase == Phase::Ownership)
            .cloned(),
    );
    set_guards(&mut ordered, family);
    Sequenced {
        steps: ordered,
        cycle: cycle.into_iter().collect(),
        deactivation_cycle,
    }
}

/// The items with an activation, in dependency order (ties in item order),
/// and the items left without an order.
///
/// # Arguments
///
/// * `steps` - The site's steps
/// * `deps` - What each plugin provides and requires
fn activation_order(
    steps: &[Step],
    deps: &BTreeMap<Slug, DepInfo>,
) -> (Vec<usize>, BTreeSet<usize>) {
    let nodes: Vec<(usize, &Slug)> = steps
        .iter()
        .filter_map(|step| match &step.action {
            Action::Activate { slug, .. } => Some((step.item, slug)),
            _ => None,
        })
        .collect();
    let slugs: Vec<&Slug> = nodes.iter().map(|(_, slug)| *slug).collect();
    let edges = dependency_edges(&slugs, deps);
    match topological(nodes.len(), &edges) {
        Ok(order) => (
            order
                .iter()
                .filter_map(|n| nodes.get(*n).map(|(item, _)| *item))
                .collect(),
            BTreeSet::new(),
        ),
        Err(stuck) => {
            let stuck_items: BTreeSet<usize> = stuck
                .iter()
                .filter_map(|n| nodes.get(*n).map(|(item, _)| *item))
                .collect();
            let order = activation_order_without(steps, deps, &stuck_items);
            (order, stuck_items)
        }
    }
}

/// The activation order of the items not in `stuck`. The stuck nodes are
/// every node in or after a cycle, so the rest is acyclic and this
/// recursion ends at once.
///
/// # Arguments
///
/// * `steps` - The site's steps
/// * `deps` - What each plugin provides and requires
/// * `stuck` - The items left out
fn activation_order_without(
    steps: &[Step],
    deps: &BTreeMap<Slug, DepInfo>,
    stuck: &BTreeSet<usize>,
) -> Vec<usize> {
    let rest: Vec<Step> = steps
        .iter()
        .filter(|step| !stuck.contains(&step.item))
        .cloned()
        .collect();
    activation_order(&rest, deps).0
}

/// The indexes (into `steps`) of the deactivations, dependents first (ties
/// in step order), and the plugins of a cycle (then: step order).
///
/// # Arguments
///
/// * `steps` - The site's steps
/// * `deps` - What each plugin provides and requires
fn deactivation_order(steps: &[Step], deps: &BTreeMap<Slug, DepInfo>) -> (Vec<usize>, Vec<Slug>) {
    let nodes: Vec<usize> = (0..steps.len())
        .filter(|i| steps.get(*i).is_some_and(|s| s.phase == Phase::Deactivate))
        .collect();
    let slugs: Vec<&Slug> = nodes
        .iter()
        .filter_map(|i| steps.get(*i).map(|s| s.action.slug()))
        .collect();
    // Reversed edges: a dependent goes before what it requires.
    let edges: Vec<(usize, usize)> = dependency_edges(&slugs, deps)
        .into_iter()
        .map(|(dependency, dependent)| (dependent, dependency))
        .collect();
    match topological(nodes.len(), &edges) {
        Ok(order) => (
            order
                .iter()
                .filter_map(|n| nodes.get(*n).copied())
                .collect(),
            Vec::new(),
        ),
        Err(stuck) => {
            let members = stuck
                .iter()
                .filter_map(|n| slugs.get(*n).map(|slug| (*slug).clone()))
                .collect();
            (nodes, members)
        }
    }
}

/// `(dependency, dependent)` edges among `slugs` (node = index): node `d`
/// before node `n` when `n` requires what `d` provides.
///
/// # Arguments
///
/// * `slugs` - The nodes' plugins
/// * `deps` - What each plugin provides and requires
fn dependency_edges(slugs: &[&Slug], deps: &BTreeMap<Slug, DepInfo>) -> Vec<(usize, usize)> {
    let mut edges = Vec::new();
    for (dependent, slug) in slugs.iter().enumerate() {
        let Some(info) = deps.get(*slug) else {
            continue;
        };
        for required in &info.requires {
            for (dependency, other) in slugs.iter().enumerate() {
                let provides = deps.get(*other).and_then(|o| o.provides.as_ref());
                if provides == Some(required) {
                    edges.push((dependency, dependent));
                }
            }
        }
    }
    edges
}

/// Guard the pass-2 steps of every item that runs an uninstall routine
/// (uninstall, reset, reinstall) with the pass-1 deactivations of other
/// items whose plugin is in the same family (plan §6.3 failure
/// propagation): the routine's effect on shared data depends on whether
/// the sibling is loaded. A `delete` runs no routine, so it never waits
/// for a sibling (plan §6.9).
///
/// # Arguments
///
/// * `steps` - The sequenced steps
/// * `family` - The family a slug belongs to
fn set_guards(steps: &mut [Step], family: &dyn Fn(&Slug) -> Option<String>) {
    let routines: BTreeSet<usize> = steps
        .iter()
        .filter(|s| matches!(s.action, Action::Uninstall { .. } | Action::Reset { .. }))
        .map(|s| s.item)
        .collect();
    let pass1: Vec<(usize, usize, Option<String>)> = steps
        .iter()
        .enumerate()
        .filter(|(_, step)| step.phase == Phase::Deactivate)
        .map(|(index, step)| (index, step.item, family(step.action.slug())))
        .collect();
    for step in steps.iter_mut().filter(|s| s.phase == Phase::Remove) {
        let Some(own) = family(step.action.slug()).filter(|_| routines.contains(&step.item)) else {
            step.guards.clear();
            continue;
        };
        step.guards = pass1
            .iter()
            .filter(|(_, item, fam)| *item != step.item && fam.as_deref() == Some(own.as_str()))
            .map(|(index, _, _)| *index)
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::model::{Cause, Verify};
    use crate::wp::{ActivationScope, DeactivateMode};

    /// A slug.
    fn slug(text: &str) -> Slug {
        Slug::new(text).unwrap()
    }

    /// A plugin providing its own slug and requiring `requires`.
    fn dep(name: &str, requires: &[&str]) -> (Slug, DepInfo) {
        (
            slug(name),
            DepInfo {
                provides: Some(slug(name)),
                requires: requires.iter().map(|r| slug(r)).collect(),
            },
        )
    }

    /// An activation step of `item`.
    fn activate(item: usize, name: &str) -> Step {
        let action = Action::Activate {
            slug: slug(name),
            scope: ActivationScope::Site,
            cause: Cause::Requested,
        };
        Step::new(
            item,
            Phase::Activate,
            action,
            Verify::Active(ActivationScope::Site),
        )
    }

    /// A health check of `item`.
    fn health(item: usize, name: &str) -> Step {
        let action = Action::HealthCheck { slug: slug(name) };
        Step::new(item, Phase::Activate, action, Verify::Boots)
    }

    /// A deactivation step of `item`.
    fn deactivate(item: usize, name: &str) -> Step {
        let action = Action::Deactivate {
            slug: slug(name),
            scope: ActivationScope::Site,
            mode: DeactivateMode::Load,
            cause: Cause::Requested,
        };
        Step::new(item, Phase::Deactivate, action, Verify::Inactive)
    }

    /// An uninstall step of `item`.
    fn uninstall(item: usize, name: &str) -> Step {
        let action = Action::Uninstall { slug: slug(name) };
        Step::new(item, Phase::Remove, action, Verify::Absent)
    }

    /// A delete step of `item`.
    fn delete(item: usize, name: &str) -> Step {
        let action = Action::Delete { slug: slug(name) };
        Step::new(item, Phase::Remove, action, Verify::Absent)
    }

    /// The `(item, phase, slug)` of each step.
    fn shape(steps: &[Step]) -> Vec<(usize, Phase, String)> {
        steps
            .iter()
            .map(|s| (s.item, s.phase, s.action.slug().to_string()))
            .collect()
    }

    /// No families.
    fn no_family(_: &Slug) -> Option<String> {
        None
    }

    #[test]
    fn topological_order_keeps_index_order_among_ties() {
        assert_eq!(topological(0, &[]), Ok(vec![]));
        assert_eq!(topological(3, &[]), Ok(vec![0, 1, 2]));
        assert_eq!(topological(3, &[(2, 0)]), Ok(vec![1, 2, 0]));
        assert_eq!(
            topological(4, &[(3, 1), (2, 1), (3, 2)]),
            Ok(vec![0, 3, 2, 1])
        );
        // Repeated edges count once.
        assert_eq!(topological(2, &[(1, 0), (1, 0)]), Ok(vec![1, 0]));
        // Out-of-range edges are ignored, never a panic.
        assert_eq!(topological(2, &[(5, 0), (0, 9)]), Ok(vec![0, 1]));
    }

    #[test]
    fn a_cycle_reports_its_nodes_and_those_after_it() {
        assert_eq!(topological(3, &[(0, 1), (1, 0)]), Err(vec![0, 1]));
        assert_eq!(
            topological(4, &[(0, 1), (1, 0), (1, 2)]),
            Err(vec![0, 1, 2])
        );
        assert_eq!(topological(2, &[(1, 1)]), Err(vec![1]), "a self-edge");
    }

    #[test]
    fn phases_run_in_plan_order_whatever_the_item_order() {
        let steps = vec![
            activate(0, "a"),
            uninstall(1, "b"),
            deactivate(1, "b"),
            deactivate(2, "c"),
        ];
        let sequenced = sequence(steps, &BTreeMap::new(), &no_family);
        assert_eq!(
            shape(&sequenced.steps),
            [
                (1, Phase::Deactivate, "b".into()),
                (2, Phase::Deactivate, "c".into()),
                (1, Phase::Remove, "b".into()),
                (0, Phase::Activate, "a".into()),
            ]
        );
    }

    #[test]
    fn every_deactivation_precedes_any_removal() {
        let steps = vec![
            deactivate(0, "a"),
            uninstall(0, "a"),
            deactivate(1, "b"),
            uninstall(1, "b"),
        ];
        let sequenced = sequence(steps, &BTreeMap::new(), &no_family);
        let phases: Vec<Phase> = sequenced.steps.iter().map(|s| s.phase).collect();
        assert_eq!(
            phases,
            [
                Phase::Deactivate,
                Phase::Deactivate,
                Phase::Remove,
                Phase::Remove
            ]
        );
    }

    #[test]
    fn activations_follow_requires_plugins_with_their_health_checks() {
        // child (item 0) requires parent (item 1).
        let steps = vec![
            activate(0, "child"),
            health(0, "child"),
            activate(1, "parent"),
            health(1, "parent"),
        ];
        let deps = BTreeMap::from([dep("child", &["parent"]), dep("parent", &[])]);
        let sequenced = sequence(steps, &deps, &no_family);
        assert_eq!(
            shape(&sequenced.steps),
            [
                (1, Phase::Activate, "parent".into()),
                (1, Phase::Activate, "parent".into()),
                (0, Phase::Activate, "child".into()),
                (0, Phase::Activate, "child".into()),
            ]
        );
        assert_eq!(sequenced.steps[1].verify, Verify::Boots);
        assert!(sequenced.cycle.is_empty());
    }

    #[test]
    fn a_dependency_is_matched_by_what_a_plugin_provides() {
        // `hello.php` is named `hello` but provides `hello-dolly`.
        let steps = vec![activate(0, "needs-hello"), activate(1, "hello")];
        let mut deps = BTreeMap::from([dep("needs-hello", &["hello-dolly"])]);
        deps.insert(
            slug("hello"),
            DepInfo {
                provides: Some(slug("hello-dolly")),
                requires: Vec::new(),
            },
        );
        let order = shape(&sequence(steps, &deps, &no_family).steps);
        assert_eq!(order[0].2, "hello");
    }

    #[test]
    fn an_activation_cycle_leaves_its_items_and_their_dependents_out() {
        let steps = vec![
            activate(0, "a"),
            deactivate(0, "x"),
            activate(1, "b"),
            activate(2, "c"),
            activate(3, "d"),
        ];
        // a ⇄ b, c requires b, d is independent.
        let deps = BTreeMap::from([
            dep("a", &["b"]),
            dep("b", &["a"]),
            dep("c", &["b"]),
            dep("d", &[]),
        ]);
        let sequenced = sequence(steps, &deps, &no_family);
        assert_eq!(sequenced.cycle, [0, 1, 2]);
        assert_eq!(shape(&sequenced.steps), [(3, Phase::Activate, "d".into())]);
    }

    #[test]
    fn a_self_requirement_is_a_cycle() {
        let deps = BTreeMap::from([dep("a", &["a"])]);
        let sequenced = sequence(vec![activate(0, "a")], &deps, &no_family);
        assert_eq!(sequenced.cycle, [0]);
        assert!(sequenced.steps.is_empty());
    }

    #[test]
    fn deactivations_run_dependents_first() {
        let steps = vec![deactivate(0, "parent"), deactivate(1, "child")];
        let deps = BTreeMap::from([dep("child", &["parent"]), dep("parent", &[])]);
        let order = shape(&sequence(steps, &deps, &no_family).steps);
        assert_eq!(order[0].2, "child");
        assert_eq!(order[1].2, "parent");
    }

    #[test]
    fn a_deactivation_cycle_falls_back_to_item_order() {
        let steps = vec![deactivate(0, "a"), deactivate(1, "b")];
        let deps = BTreeMap::from([dep("a", &["b"]), dep("b", &["a"])]);
        let sequenced = sequence(steps, &deps, &no_family);
        let order = shape(&sequenced.steps);
        assert_eq!((order[0].2.as_str(), order[1].2.as_str()), ("a", "b"));
        assert_eq!(sequenced.deactivation_cycle, [slug("a"), slug("b")]);
        assert!(sequenced.cycle.is_empty(), "deactivations block nothing");
    }

    #[test]
    fn pass_two_is_guarded_by_family_deactivations_of_other_items_only() {
        let family = |s: &Slug| match s.as_str() {
            "free" | "pro" => Some("fam".to_string()),
            _ => None,
        };
        let steps = vec![
            deactivate(0, "free"),
            uninstall(0, "free"),
            deactivate(1, "pro"),
            uninstall(1, "pro"),
            deactivate(2, "other"),
            uninstall(2, "other"),
            deactivate(3, "free"),
            delete(3, "free"),
        ];
        let sequenced = sequence(steps, &BTreeMap::new(), &family);
        let guards: Vec<(String, Vec<usize>)> = sequenced
            .steps
            .iter()
            .map(|s| (s.action.slug().to_string(), s.guards.clone()))
            .collect();
        assert_eq!(
            guards,
            [
                ("free".into(), vec![]),
                ("pro".into(), vec![]),
                ("other".into(), vec![]),
                ("free".into(), vec![]),
                // free's uninstall waits for the other items' family
                // deactivations (steps 1 and 3), pro's for free's (0, 3);
                // `other` for nobody, and a delete never waits.
                ("free".into(), vec![1, 3]),
                ("pro".into(), vec![0, 3]),
                ("other".into(), vec![]),
                ("free".into(), vec![]),
            ]
        );
    }
}
