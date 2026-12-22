// AI-hint: Holds back a verb's dispatch while its conflict group is busy or its parallel limit is reached.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolconflict.py, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs
use super::verbcatalog::VerbCatalog;
use crate::{
    app::{App, Part},
    py,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// A number of places, and how many dispatches wait for one.
struct Places {
    size: usize,
    free: Arc<Semaphore>,
    waiting: AtomicUsize,
}

impl Places {
    fn new(size: usize) -> Places {
        Places {
            size,
            free: Arc::new(Semaphore::new(size)),
            waiting: AtomicUsize::new(0),
        }
    }

    async fn take(&self) -> Option<OwnedSemaphorePermit> {
        /// Counted down on drop: a wait may be cancelled.
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting(&self.waiting);
        // Fails only for a closed semaphore, and these are never closed.
        self.free.clone().acquire_owned().await.ok()
    }

    fn taken(&self) -> usize {
        self.size - self.free.available_permits()
    }
}

/// `_TOOL_CONFLICT`: the gate for the server's own verb catalog.
pub struct ConflictGate {
    /// The verbs with a `parallel_limit`, in catalog order.
    limits: Vec<(String, Places)>,
    /// The verbs with a `conflict_group`, in catalog order.
    verb_groups: Vec<(String, String)>,
    groups: HashMap<String, Places>,
}

/// The right to run one dispatch; dropping it gives the verb's and the group's places back.
#[must_use]
pub struct Guard {
    /// The verb's, then the group's: they are given back in this order.
    _places: [Option<OwnedSemaphorePermit>; 2],
}

fn find<'a, T>(rows: &'a [(String, T)], verb: &str) -> Option<&'a T> {
    rows.iter().find(|row| row.0 == verb).map(|row| &row.1)
}

impl ConflictGate {
    pub fn from_catalog(catalog: &Value) -> ConflictGate {
        let mut gate = ConflictGate {
            limits: Vec::new(),
            verb_groups: Vec::new(),
            groups: HashMap::new(),
        };
        for (verb, row) in catalog.as_object().into_iter().flatten() {
            let limit = py::int(&row["parallel_limit"]).unwrap_or(0);
            if let Some(limit) = usize::try_from(limit).ok().filter(|limit| *limit > 0) {
                let places = Places::new(limit.min(Semaphore::MAX_PERMITS));
                gate.limits.push((verb.clone(), places));
            }
            let group = py::str_or_empty(&row["conflict_group"]).trim().to_owned();
            if !group.is_empty() {
                gate.verb_groups.push((verb.clone(), group.clone()));
                gate.groups.entry(group).or_insert_with(|| Places::new(1));
            }
        }
        gate
    }

    /// Waits for the verb's group, then for the verb. An unconstrained verb never waits.
    pub fn guard<'a>(&'a self, verb: &'a str) -> BoxFuture<'a, Guard> {
        Box::pin(async move {
            let group = find(&self.verb_groups, verb).and_then(|group| self.groups.get(group));
            let group = match group {
                Some(places) => places.take().await,
                None => None,
            };
            let verb = match find(&self.limits, verb) {
                Some(places) => places.take().await,
                None => None,
            };
            Guard {
                _places: [verb, group],
            }
        })
    }

    /// The limits and groups, and the dispatches that run and wait now, for `/v1/scheduler`.
    pub fn stats(&self) -> Value {
        let names: BTreeSet<&String> = self.verb_groups.iter().map(|(_, group)| group).collect();
        let now = |count: fn(&Places) -> usize| {
            let verbs = self.limits.iter().map(|(name, places)| (name, places));
            let groups = names.iter().filter_map(|&n| Some((n, self.groups.get(n)?)));
            json!({"verbs": busy(verbs, count), "groups": busy(groups, count)})
        };
        let limits = self
            .limits
            .iter()
            .map(|(verb, p)| (verb.clone(), p.size.into()));
        let groups = self.verb_groups.iter().cloned();
        json!({
            "verbs_limited": self.limits.len(),
            "verb_limits": limits.collect::<Map<_, Value>>(),
            "groups": names,
            "verb_groups": groups.map(|(verb, group)| (verb, group.into())).collect::<Map<_, Value>>(),
            "in_flight": now(Places::taken),
            "waiting": now(|places| places.waiting.load(Ordering::Relaxed)),
        })
    }
}

/// The counts above zero, by name.
fn busy<'a>(
    places: impl Iterator<Item = (&'a String, &'a Places)>,
    count: fn(&Places) -> usize,
) -> Map<String, Value> {
    places
        .map(|(name, places)| (name.clone(), count(places)))
        .filter(|(_, count)| *count > 0)
        .map(|(name, count)| (name, count.into()))
        .collect()
}

impl Part for ConflictGate {
    fn build(app: &App) -> Self {
        ConflictGate::from_catalog(&app.part::<VerbCatalog>().verbs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    fn gate() -> ConflictGate {
        ConflictGate::from_catalog(&json!({
            "open_app": {"conflict_group": "ui"},
            "focus": {"conflict_group": " ui ", "parallel_limit": 1},
            "search": {"parallel_limit": 2},
            "plain": {"parallel_limit": 0},
            "bad_limit": {"parallel_limit": "nope"},
            "not_a_row": "ignore me",
        }))
    }

    #[test]
    fn a_verb_waits_for_its_group_and_its_limit() {
        let gate = gate();
        let enter = |verb| gate.guard(verb).now_or_never();
        let plain: Vec<_> = (0..5).map(|_| enter("plain").unwrap()).collect();
        assert_eq!(plain.len(), 5);
        let (one, two) = (enter("search").unwrap(), enter("search"));
        assert!(two.is_some() && enter("search").is_none());
        drop(one);
        assert!(enter("search").is_some());
        let ui = enter("open_app").unwrap();
        assert!(enter("focus").is_none());
        drop(ui);
        assert!(enter("focus").is_some());
        assert_eq!(
            gate.stats()["in_flight"],
            json!({"verbs": {"search": 1}, "groups": {}})
        );
    }

    #[test]
    fn a_cancelled_wait_leaves_nothing_behind() {
        let gate = gate();
        let held = gate.guard("focus").now_or_never().unwrap();
        let mut waiter = gate.guard("open_app");
        assert!((&mut waiter).now_or_never().is_none());
        assert_eq!(
            gate.stats(),
            json!({
                "verbs_limited": 2,
                "verb_limits": {"focus": 1, "search": 2},
                "groups": ["ui"],
                "verb_groups": {"open_app": "ui", "focus": "ui"},
                "in_flight": {"verbs": {"focus": 1}, "groups": {"ui": 1}},
                "waiting": {"verbs": {}, "groups": {"ui": 1}},
            })
        );
        drop(waiter);
        drop(held);
        let idle = json!({"verbs": {}, "groups": {}});
        assert_eq!(gate.stats()["waiting"], idle);
        assert_eq!(gate.stats()["in_flight"], idle);
        assert!(gate.guard("open_app").now_or_never().is_some());
    }
}
