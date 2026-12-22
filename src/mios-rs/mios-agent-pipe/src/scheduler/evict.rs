// AI-hint: Builds the SQL that finds and deletes evictable knowledge rows, and works out how many rows one sweep may remove.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/evict.py, src/mios-rs/mios-agent-pipe/src/memory/knowledge.rs, src/mios-rs/mios-agent-pipe/src/scheduler/cold_evict.rs
use crate::py;
use serde_json::{json, Value};

/// The condition for evictable rows; its placeholders are the `%(name)s` keys of `evict_params`.
pub fn evict_where(with_ttl: bool) -> String {
    let mut condition = "COALESCE(tier, 'warm') <> 'hot' \
                         AND COALESCE(satisfied, false) <> TRUE \
                         AND COALESCE(pinned, false) <> TRUE \
                         AND COALESCE(access_count, 0) < %(min_access)s"
        .to_owned();
    if with_ttl {
        condition.push_str(
            " AND COALESCE(last_access, ts) < now() - make_interval(days => %(ttl_days)s)",
        );
    }
    condition
}

pub fn order_by(cap: bool) -> String {
    if cap {
        "COALESCE(access_count, 0) ASC, COALESCE(last_access, ts) ASC".into()
    } else {
        "COALESCE(last_access, ts) ASC".into()
    }
}

/// `table` is a checked identifier, never user input, here and below.
pub fn count_sql(table: &str, condition: &str) -> String {
    format!("SELECT count(*) AS c FROM {table} WHERE {condition}")
}

pub fn select_ids_sql(table: &str, condition: &str, order: &str) -> String {
    format!("SELECT id FROM {table} WHERE {condition} ORDER BY {order} LIMIT %(limit)s")
}

/// Takes the parameter `ids`, a list of integers.
pub fn delete_ids_sql(table: &str) -> String {
    format!("DELETE FROM {table} WHERE id = ANY(%(ids)s)")
}

/// `limit` is 0 for the count query, which does not use it.
pub fn evict_params(min_access: i64, ttl_days: i64, limit: i64) -> Value {
    json!({"min_access": min_access, "ttl_days": ttl_days, "limit": limit.max(0)})
}

/// The count in the rows of `count_sql`; 0 when there is none.
pub fn parse_count(rows: &[Value]) -> i64 {
    rows.iter()
        .find(|row| row.is_object())
        .and_then(|row| py::int(&row["c"]))
        .unwrap_or(0)
}

/// The whole-number ids in the rows of `select_ids_sql`.
pub fn parse_ids(rows: &[Value]) -> Vec<i64> {
    rows.iter().filter_map(|row| py::int(&row["id"])).collect()
}

/// `{"overflow", "ttl_delete", "cap_delete"}`: expired rows first, then rows over the cap, within `batch`.
pub fn plan_sweep(total: i64, ttl_candidates: i64, max_rows: i64, batch: i64) -> Value {
    let batch = batch.max(0);
    let ttl_delete = ttl_candidates.max(0).min(batch);
    let overflow = (total - max_rows.max(0)).max(0);
    json!({"overflow": overflow, "ttl_delete": ttl_delete, "cap_delete": overflow.min(batch - ttl_delete)})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_statements_are_the_python_ones() {
        assert_eq!(
            select_ids_sql("knowledge", &evict_where(true), &order_by(false)),
            "SELECT id FROM knowledge WHERE COALESCE(tier, 'warm') <> 'hot' AND COALESCE(satisfied, false) <> TRUE AND COALESCE(pinned, false) <> TRUE AND COALESCE(access_count, 0) < %(min_access)s AND COALESCE(last_access, ts) < now() - make_interval(days => %(ttl_days)s) ORDER BY COALESCE(last_access, ts) ASC LIMIT %(limit)s"
        );
        assert_eq!(
            count_sql("knowledge", &evict_where(false)),
            "SELECT count(*) AS c FROM knowledge WHERE COALESCE(tier, 'warm') <> 'hot' AND COALESCE(satisfied, false) <> TRUE AND COALESCE(pinned, false) <> TRUE AND COALESCE(access_count, 0) < %(min_access)s"
        );
    }

    #[test]
    fn rows_that_do_not_read_count_as_nothing() {
        assert_eq!(
            parse_count(&[json!([1]), json!({"c": 42}), json!({"c": 7})]),
            42
        );
        assert_eq!(parse_count(&[json!({"x": 1}), json!({"c": 7})]), 0);
        assert_eq!(parse_count(&[]), 0);
        let rows = [
            json!({"id": 5}),
            json!({"id": null}),
            json!({"nope": 1}),
            json!(3),
            json!({"id": "7"}),
        ];
        assert_eq!(parse_ids(&rows), [5, 7]);
        assert_eq!(
            evict_params(2, 90, -5),
            json!({"min_access": 2, "ttl_days": 90, "limit": 0})
        );
    }

    #[test]
    fn a_sweep_removes_expired_rows_first_within_the_batch() {
        let plan = |overflow, ttl, cap| json!({"overflow": overflow, "ttl_delete": ttl, "cap_delete": cap});
        assert_eq!(plan_sweep(1000, 30, 900, 50), plan(100, 30, 20));
        assert_eq!(plan_sweep(1000, 80, 900, 50), plan(100, 50, 0));
        assert_eq!(plan_sweep(100, 0, 900, 50), plan(0, 0, 0));
        assert_eq!(plan_sweep(10, -3, -1, -5), plan(10, 0, 0));
    }
}
