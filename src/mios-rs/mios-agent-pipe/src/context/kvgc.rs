// AI-hint: Decides which saved KV slot files to delete, by age and then by total size.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/kvgc.py
use crate::py;
use serde_json::Value;
use std::collections::HashSet;

pub struct GcPlan {
    /// Paths to delete.
    pub evict: Vec<String>,
    pub freed_bytes: i64,
}

/// `files` are `{path, mtime, size}`; a `ttl_s` or `max_bytes` of 0 turns that rule off, and paths in `protect` are never evicted.
pub fn plan_gc(
    files: &[Value],
    ttl_s: f64,
    max_bytes: i64,
    now: f64,
    protect: &HashSet<String>,
) -> GcPlan {
    struct Slot {
        path: String,
        mtime: f64,
        size: i64,
    }
    let or_zero = |value: &Value| match py::truthy(value) {
        true => value.clone(),
        false => Value::from(0),
    };
    let slots: Vec<Slot> = files
        .iter()
        .filter(|file| file.is_object())
        .filter_map(|file| {
            Some(Slot {
                path: py::str(&file["path"]),
                mtime: py::float(&or_zero(&file["mtime"]))?,
                size: py::int(&or_zero(&file["size"]))?,
            })
        })
        .collect();
    let expired = |slot: &Slot| ttl_s != 0.0 && now - slot.mtime > ttl_s;
    let (old, live): (Vec<&Slot>, Vec<&Slot>) = slots
        .iter()
        .partition(|slot| !protect.contains(&slot.path) && expired(slot));
    let mut evict: Vec<String> = old.iter().map(|slot| slot.path.clone()).collect();

    let mut total: i64 = live.iter().map(|slot| slot.size).sum();
    if max_bytes != 0 {
        let mut oldest_first: Vec<&Slot> = live
            .into_iter()
            .filter(|slot| !protect.contains(&slot.path))
            .collect();
        oldest_first.sort_by(|a, b| a.mtime.total_cmp(&b.mtime));
        for slot in oldest_first {
            if total <= max_bytes {
                break;
            }
            evict.push(slot.path.clone());
            total -= slot.size;
        }
    }
    let gone: HashSet<&String> = evict.iter().collect();
    let freed_bytes = slots
        .iter()
        .filter(|slot| gone.contains(&slot.path))
        .map(|slot| slot.size)
        .sum();
    GcPlan { evict, freed_bytes }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::App, context::compact};
    use rand::{rngs::StdRng, Rng, SeedableRng};
    use serde_json::json;

    /// `files` are (path, age in seconds, size).
    fn plan(files: &[(&str, f64, i64)], ttl_s: f64, max: i64, keep: &str) -> (String, i64) {
        let files: Vec<Value> = files
            .iter()
            .map(|(path, age, size)| json!({"path": path, "mtime": 1e6 - age, "size": size}))
            .collect();
        let plan = plan_gc(&files, ttl_s, max, 1e6, &HashSet::from([keep.to_owned()]));
        (plan.evict.join(" "), plan.freed_bytes)
    }

    #[test]
    fn files_go_by_age_then_oldest_first_and_never_while_protected() {
        let ages = [("a", 10.0, 100), ("b", 5000.0, 7), ("c", 9999.0, 100)];
        let even = ages.map(|(path, age, _)| (path, age, 100));
        let steps = ["f0", "f1", "f2", "f3", "f4"];
        let steps: Vec<_> = (0..5).map(|i| (steps[i], i as f64 * 10.0, 100)).collect();
        let live = [("live", 9999.0, 1000), ("b", 50.0, 100), ("c", 60.0, 100)];
        let old = [("live", 9999.0, 1000), ("old", 8888.0, 1000)];
        let fresh = [("live", 1.0, 1000), ("p1", 50.0, 100), ("p2", 60.0, 100)];
        let one = [("a", 1.0, 10)];
        for (label, files, ttl_s, max, keep, evicted, freed) in [
            ("older than the limit", &ages[..], 3600.0, 0, "", "b c", 107),
            ("freed bytes add up", &even, 3600.0, 0, "", "b c", 200),
            ("oldest until the rest fits", &ages, 0.0, 150, "", "c", 100),
            (
                "three of five to fit",
                &steps,
                0.0,
                250,
                "",
                "f4 f3 f2",
                300,
            ),
            ("age, then size", &ages, 9000.0, 101, "", "c b", 107),
            ("both rules off", &ages, 0.0, 0, "", "", 0),
            ("both rules off, one file", &one, 0.0, 0, "", "", 0),
            ("under both limits", &one, 3600.0, 1000, "", "", 0),
            ("exactly at both limits", &even, 9999.0, 300, "", "", 0),
            ("no files", &[], 3600.0, 100, "", "", 0),
            ("protected from age", &live, 3600.0, 0, "live", "", 0),
            (
                "only the other old one",
                &old,
                3600.0,
                0,
                "live",
                "old",
                1000,
            ),
            (
                "counted, not evicted",
                &live,
                3600.0,
                150,
                "live",
                "c b",
                200,
            ),
            ("nor by size alone", &fresh, 0.0, 150, "live", "p2 p1", 200),
        ] {
            let got = plan(files, ttl_s, max, keep);
            assert_eq!(got, (evicted.to_owned(), freed), "{label}");
        }

        let odd = [
            json!({"path": "x", "mtime": "soon", "size": 1}),
            json!({"path": "y"}),
        ];
        let odd = plan_gc(&odd, 1.0, 1, 10.0, &HashSet::new());
        let expected = (vec!["y".to_owned()], 0);
        assert_eq!((odd.evict, odd.freed_bytes), expected, "unreadable numbers");

        let mut rng = StdRng::seed_from_u64(1788);
        for round in 0..300 {
            let names: Vec<String> = (0..rng.gen_range(0..=12))
                .map(|i| format!("f{i}"))
                .collect();
            let files: Vec<Value> = names
                .iter()
                .map(|path| json!({"path": path, "mtime": rng.gen_range(0.0..1000.0), "size": rng.gen_range(0..=500)}))
                .collect();
            let pinned: HashSet<String> = names
                .iter()
                .filter(|_| rng.gen_bool(0.4))
                .cloned()
                .collect();
            let ttl_s = [0.0, 100.0, 500.0][rng.gen_range(0..3)];
            let max = [0, 100, 1000][rng.gen_range(0..3)];
            let evict = plan_gc(&files, ttl_s, max, 1000.0, &pinned).evict;
            assert!(
                !evict.iter().any(|path| pinned.contains(path)),
                "random {round}: {files:?} {pinned:?} {ttl_s} {max} -> {evict:?}"
            );
        }
    }

    #[test]
    fn compaction_of_the_shared_example_is_unchanged() {
        let app = App::for_test("", &[("MIOS_TOKENIZER_BACKEND", "heuristic")]);
        let mut chat = vec![json!({"role": "system", "content": "s".repeat(40)})];
        chat.extend((0..8).map(|i| {
            let role = ["assistant", "user"][i % 2];
            json!({"role": role, "content": "m".repeat(8 * (i + 1))})
        }));
        for (budget, needed, summarized, kept) in [
            (60, true, 4, &[40, 32, 48, 56, 64][..]),
            (500, false, 0, &[40, 8, 16, 24, 32, 40, 48, 56, 64]),
        ] {
            let plan = compact::plan_compaction(&app, &chat, budget, 2);
            let lengths: Vec<usize> = plan
                .to_keep
                .iter()
                .map(|m| py::len(m["content"].as_str().unwrap()))
                .collect();
            assert_eq!(
                (plan.needed, plan.to_summarize.len(), &lengths[..]),
                (needed, summarized, kept),
                "budget {budget}"
            );
        }
    }
}
