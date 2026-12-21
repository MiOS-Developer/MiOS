// AI-hint: Builds the SQL that finds and deletes evictable knowledge rows, and works out how many rows one sweep may remove.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/evict.py, src/mios-rs/mios-agent-pipe/src/memory/knowledge.rs, src/mios-rs/mios-agent-pipe/src/scheduler/cold_evict.rs
use serde_json::{json, Value};

/// The condition for evictable rows; its placeholders are the `%(name)s` keys of `evict_params`.
pub fn evict_where(with_ttl: bool) -> String {
    todo!("port")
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
    todo!("port")
}

pub fn parse_ids(rows: &[Value]) -> Vec<i64> {
    todo!("port")
}

/// `{"overflow", "ttl_delete", "cap_delete"}`: expired rows first, then rows over the cap, within `batch`.
pub fn plan_sweep(total: i64, ttl_candidates: i64, max_rows: i64, batch: i64) -> Value {
    todo!("port")
}
