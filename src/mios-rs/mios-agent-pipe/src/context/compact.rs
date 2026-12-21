// AI-hint: Decides which messages of an over-long conversation are summarised and which are kept word for word.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/compact.py
use crate::{app::App, context::tokenize, py};
use serde_json::Value;
use std::sync::Arc;

pub struct CompactionPlan {
    /// Oldest messages, to be folded into a summary.
    pub to_summarize: Vec<Value>,
    pub to_keep: Vec<Value>,
    /// False when the history already fits or nothing can be evicted.
    pub needed: bool,
}

/// System and developer messages are always kept (`keep_system=True`, the only form callers use).
pub fn plan_compaction(
    app: &Arc<App>,
    messages: &[Value],
    budget: i64,
    keep_recent: usize,
) -> CompactionPlan {
    let messages: Vec<&Value> = messages.iter().filter(|m| m.is_object()).collect();
    let owned: Vec<Value> = messages.iter().copied().cloned().collect();
    let total = tokenize::count_messages(app, &owned, None);
    split(&messages, budget, keep_recent, total, |text| {
        tokenize::count_text(app, text)
    })
}

/// The latest messages stay whatever they cost; older ones are taken newest first while they fit.
fn split(
    messages: &[&Value],
    budget: i64,
    keep_recent: usize,
    total: i64,
    count: impl Fn(&str) -> i64,
) -> CompactionPlan {
    if total <= budget.max(0) {
        return CompactionPlan {
            to_summarize: Vec::new(),
            to_keep: messages.iter().copied().cloned().collect(),
            needed: false,
        };
    }
    let mut keep: Vec<bool> = messages
        .iter()
        .map(|m| matches!(m["role"].as_str(), Some("system" | "developer")))
        .collect();
    let mut older: Vec<usize> = (0..messages.len()).filter(|i| !keep[*i]).collect();
    for i in older.split_off(older.len().saturating_sub(keep_recent)) {
        keep[i] = true;
    }
    let cost = |i: usize| count(&py::str_or_empty(&messages[i]["content"]));
    let mut used: i64 = (0..messages.len()).filter(|i| keep[*i]).map(cost).sum();
    for i in older.into_iter().rev() {
        let tokens = cost(i);
        if used + tokens <= budget {
            keep[i] = true;
            used += tokens;
        }
    }
    let part = |kept: bool| -> Vec<Value> {
        let rows = messages.iter().zip(&keep).filter(|(_, k)| **k == kept);
        rows.map(|(m, _)| (*m).clone()).collect()
    };
    let to_summarize = part(false);
    CompactionPlan {
        needed: !to_summarize.is_empty(),
        to_summarize,
        to_keep: part(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn planned(messages: &[Value], budget: i64, keep_recent: usize) -> (String, String, bool) {
        let count = |text: &str| py::len(text) as i64 / 4;
        let total = messages
            .iter()
            .map(|m| count(&py::str_or_empty(&m["content"])))
            .sum();
        let rows: Vec<&Value> = messages.iter().collect();
        let plan = split(&rows, budget, keep_recent, total, count);
        let ids = |rows: &[Value]| rows.iter().map(|m| py::str(&m["id"])).collect::<String>();
        (ids(&plan.to_keep), ids(&plan.to_summarize), plan.needed)
    }

    #[test]
    fn system_and_recent_messages_stay_and_older_ones_only_when_they_fit() {
        let sizes = [("system", 80), ("user", 40), ("tool", 400), ("user", 40)];
        let more = [("developer", 8), ("assistant", 80), ("user", 200)];
        let chat: Vec<Value> = sizes
            .iter()
            .chain(&more)
            .enumerate()
            .map(|(i, (role, n))| json!({"role": role, "content": "x".repeat(*n), "id": i}))
            .collect();
        let expect = |keep: &str, cut: &str, needed| (keep.to_owned(), cut.to_owned(), needed);
        assert_eq!(planned(&chat, 212, 4), expect("0123456", "", false));
        assert_eq!(planned(&chat, 120, 2), expect("013456", "2", true));
        assert_eq!(planned(&chat, 102, 2), expect("03456", "12", true));
        // Over budget with only the forced ones, which stay all the same.
        assert_eq!(planned(&chat, -5, 1), expect("046", "1235", true));
        assert_eq!(planned(&chat, 40, 0), expect("034", "1256", true));
        // Nothing can be evicted.
        assert_eq!(planned(&chat, 1, 9), expect("0123456", "", false));
    }
}
