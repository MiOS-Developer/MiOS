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
    fn statements_rows_and_sweeps_are_the_python_ones() {
        let base = "COALESCE(tier, 'warm') <> 'hot' AND COALESCE(satisfied, false) <> TRUE AND COALESCE(pinned, false) <> TRUE AND COALESCE(access_count, 0) < %(min_access)s";
        let old = "COALESCE(last_access, ts) < now() - make_interval(days => %(ttl_days)s)";
        let select = |cap: bool| select_ids_sql("knowledge", &evict_where(!cap), &order_by(cap));
        for (label, sql, expected) in [
            (
                "expired rows, longest unused first",
                select(false),
                format!("SELECT id FROM knowledge WHERE {base} AND {old} ORDER BY COALESCE(last_access, ts) ASC LIMIT %(limit)s"),
            ),
            (
                "rows over the cap, least recalled first",
                select(true),
                format!("SELECT id FROM knowledge WHERE {base} ORDER BY COALESCE(access_count, 0) ASC, COALESCE(last_access, ts) ASC LIMIT %(limit)s"),
            ),
            (
                "count",
                count_sql("knowledge", &evict_where(false)),
                format!("SELECT count(*) AS c FROM knowledge WHERE {base}"),
            ),
            (
                "count of expired rows",
                count_sql("knowledge", &evict_where(true)),
                format!("SELECT count(*) AS c FROM knowledge WHERE {base} AND {old}"),
            ),
            (
                "delete",
                delete_ids_sql("knowledge"),
                "DELETE FROM knowledge WHERE id = ANY(%(ids)s)".to_owned(),
            ),
        ] {
            assert_eq!(sql, expected, "{label}");
        }

        for (given, limit) in [((2, 90, 50), 50), ((2, 90, -5), 0), ((0, 0, -5), 0)] {
            let (min_access, ttl_days, asked) = given;
            assert_eq!(
                evict_params(min_access, ttl_days, asked),
                json!({"min_access": min_access, "ttl_days": ttl_days, "limit": limit}),
                "{given:?}"
            );
        }

        // Rows that do not read count as nothing.
        for (rows, count) in [
            (json!([{"c": 42}]), 42),
            (json!([[1], {"c": 42}, {"c": 7}]), 42),
            (json!([{"x": 1}]), 0),
            (json!([{"x": 1}, {"c": 7}]), 0),
            (json!([]), 0),
        ] {
            assert_eq!(parse_count(rows.as_array().unwrap()), count, "{rows}");
        }
        for (rows, ids) in [
            (json!([{"id": 1}, {"id": 2}, {"id": 3}]), &[1, 2, 3][..]),
            (
                json!([{"id": 5}, {"id": null}, {"nope": 1}, 3, {"id": "7"}]),
                &[5, 7],
            ),
            (json!([]), &[]),
        ] {
            assert_eq!(parse_ids(rows.as_array().unwrap()), ids, "{rows}");
        }

        for (label, (total, expired, max_rows, batch), (overflow, ttl, cap)) in [
            ("the cap gets the rest", (1000, 30, 900, 50), (100, 30, 20)),
            (
                "expired rows fill the batch",
                (1000, 80, 900, 50),
                (100, 50, 0),
            ),
            ("nothing over the cap", (100, 0, 900, 50), (0, 0, 0)),
            ("negative numbers count as 0", (10, -3, -1, -5), (10, 0, 0)),
        ] {
            assert_eq!(
                plan_sweep(total, expired, max_rows, batch),
                json!({"overflow": overflow, "ttl_delete": ttl, "cap_delete": cap}),
                "{label}"
            );
        }
    }
}
