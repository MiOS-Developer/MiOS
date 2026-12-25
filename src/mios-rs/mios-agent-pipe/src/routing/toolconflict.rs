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
    use futures_util::{future::join_all, FutureExt};
    use std::time::Duration;

    #[tokio::test]
    async fn a_verb_waits_for_its_group_and_its_limit_and_gives_its_places_back() {
        let catalog = json!({
            "open_app": {"conflict_group": "ui"},
            "focus": {"conflict_group": " ui ", "parallel_limit": 1},
            "play": {"conflict_group": "audio"},
            "one": {"parallel_limit": 1},
            "search": {"parallel_limit": "2"},
            "pair": {"parallel_limit": 2},
            "plain": {"section": "X"},
            "zero_limit": {"parallel_limit": 0},
            "bad_limit": {"parallel_limit": "nope"},
            "not_a_row": "ignore me",
        });
        let idle = json!({"verbs": {}, "groups": {}});
        // The verbs in the order they ask, and which of them may run at once.
        for (verbs, runs) in [
            (vec!["unknown"; 5], vec![true; 5]),
            (vec!["plain"; 5], vec![true; 5]),
            (vec!["zero_limit"; 5], vec![true; 5]),
            (vec!["bad_limit"; 5], vec![true; 5]),
            (vec!["not_a_row"; 5], vec![true; 5]),
            (vec!["one"; 3], vec![true, false, false]),
            (vec!["search"; 4], vec![true, true, false, false]),
            (vec!["pair"; 4], vec![true, true, false, false]),
            (vec!["open_app"; 2], vec![true, false]),
            (
                vec!["open_app", "focus", "focus", "open_app"],
                vec![true, false, false, false],
            ),
            (
                vec!["focus", "open_app", "focus", "open_app"],
                vec![true, false, false, false],
            ),
            (
                vec!["open_app", "play", "open_app", "play"],
                vec![true, true, false, false],
            ),
        ] {
            let gate = ConflictGate::from_catalog(&catalog);
            let mut entries: Vec<_> = verbs
                .iter()
                .map(|verb| {
                    let mut entry = gate.guard(verb);
                    let guard = (&mut entry).now_or_never();
                    (entry, guard)
                })
                .collect();
            let now: Vec<bool> = entries.iter().map(|(_, guard)| guard.is_some()).collect();
            assert_eq!(now, runs, "{verbs:?}");
            // The waits are cancelled first, then the holders finish.
            entries.retain(|(_, guard)| guard.is_some());
            assert_eq!(gate.stats()["waiting"], idle, "{verbs:?}");
            drop(entries);
            assert_eq!(gate.stats()["in_flight"], idle, "{verbs:?}");
            // Everyone gets a turn, also after one that failed.
            let (live, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let all = join_all(verbs.iter().map(|verb| async {
                let _guard = gate.guard(verb).await;
                peak.fetch_max(live.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(5)).await;
                live.fetch_sub(1, Ordering::Relaxed);
                Err::<(), _>("boom")
            }));
            let done = tokio::time::timeout(Duration::from_secs(5), all).await;
            assert_eq!(done.map(|all| all.len()), Ok(verbs.len()), "{verbs:?}");
            let most = runs.iter().filter(|runs| **runs).count();
            assert_eq!(peak.into_inner(), most, "{verbs:?}");
            assert_eq!(gate.stats()["in_flight"], idle, "{verbs:?}");
        }
        let gate = ConflictGate::from_catalog(&catalog);
        let _held = ["focus", "search"].map(|verb| gate.guard(verb).now_or_never().unwrap());
        let mut waiter = gate.guard("open_app");
        assert!((&mut waiter).now_or_never().is_none());
        assert_eq!(
            gate.stats(),
            json!({
                "verbs_limited": 4,
                "verb_limits": {"focus": 1, "one": 1, "search": 2, "pair": 2},
                "groups": ["audio", "ui"],
                "verb_groups": {"open_app": "ui", "focus": "ui", "play": "audio"},
                "in_flight": {"verbs": {"focus": 1, "search": 1}, "groups": {"ui": 1}},
                "waiting": {"verbs": {}, "groups": {"ui": 1}},
            })
        );
    }
}
