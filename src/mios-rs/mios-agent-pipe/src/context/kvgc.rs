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
    use serde_json::json;

    fn plan(files: &[(&str, f64, i64)], ttl_s: f64, max: i64, keep: &str) -> (String, i64) {
        let files: Vec<Value> = files
            .iter()
            .map(|(path, age, size)| json!({"path": path, "mtime": 1e6 - age, "size": size}))
            .collect();
        let plan = plan_gc(&files, ttl_s, max, 1e6, &HashSet::from([keep.to_owned()]));
        (plan.evict.join(" "), plan.freed_bytes)
    }

    #[test]
    fn old_files_go_first_then_the_oldest_until_the_rest_fits() {
        let files = [("a", 10.0, 100), ("b", 5000.0, 7), ("c", 9999.0, 100)];
        assert_eq!(plan(&files, 3600.0, 0, ""), ("b c".into(), 107));
        assert_eq!(plan(&files, 0.0, 150, ""), ("c".into(), 100));
        assert_eq!(plan(&files, 9000.0, 101, ""), ("c b".into(), 107));
        assert_eq!(plan(&files, 0.0, 0, ""), (String::new(), 0));
        assert_eq!(plan(&[], 3600.0, 100, ""), (String::new(), 0));
    }

    #[test]
    fn protected_files_count_towards_the_cap_but_stay() {
        let files = [("live", 9999.0, 1000), ("b", 50.0, 100), ("c", 60.0, 100)];
        assert_eq!(plan(&files, 3600.0, 0, "live"), (String::new(), 0));
        assert_eq!(plan(&files, 3600.0, 150, "live"), ("c b".into(), 200));
    }

    #[test]
    fn a_file_whose_numbers_do_not_read_is_left_alone() {
        let files = [
            json!({"path": "x", "mtime": "soon", "size": 1}),
            json!({"path": "y"}),
        ];
        let plan = plan_gc(&files, 1.0, 1, 10.0, &HashSet::new());
        assert_eq!((plan.evict, plan.freed_bytes), (vec!["y".to_owned()], 0));
    }
}
