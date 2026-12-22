// AI-hint: Finds a stored run template whose intent matches a new request, by exact key or by word overlap.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/replay.py, src/mios-rs/mios-agent-pipe/src/routing/run_template.rs
use std::{collections::BTreeSet, sync::LazyLock};

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::py;

/// Words that carry no intent. A longer list would give different requests the same key.
const STOPWORDS: &str = "
a an the and or but if then than of to in on at by for with from into over
is are was were be been being do does did done can could will would shall
should may might must i me my we our you your it its this that these those
please just now also there here what which who whom how why when where
";

/// The request's significant words, sorted, each once.
fn normalize_tokens(text: &str) -> BTreeSet<String> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("[A-Za-z0-9_]+").unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    WORD.find_iter(&text.to_lowercase())
        .map(|word| word.as_str())
        .filter(|word| !STOPWORDS.split_whitespace().any(|stop| stop == *word))
        .map(str::to_owned)
        .collect()
}

fn key_of(words: &BTreeSet<String>) -> String {
    if words.is_empty() {
        return String::new();
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    short_hash(&words.join(" "))
}

/// The first 16 hex digits of the text's SHA-256.
pub(super) fn short_hash(text: &str) -> String {
    Sha256::digest(text)
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Short hash of a request's significant words in any order; empty when it has none, which matches nothing.
pub fn intent_key(text: &str) -> String {
    key_of(&normalize_tokens(text))
}

/// Shared words over all words, 0 to 1; 0 when either set is empty.
fn similarity(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    match a.intersection(b).count() {
        0 => 0.0,
        shared => shared as f64 / a.union(b).count() as f64,
    }
}

/// The best stored template or None, its score, and the reason for the log.
pub fn match_template<'a>(
    text: &str,
    templates: &'a [Value],
    threshold: f64,
) -> (Option<&'a Value>, f64, String) {
    let words = normalize_tokens(text);
    let key = key_of(&words);
    if key.is_empty() {
        return (None, 0.0, "empty intent".into());
    }
    if templates.is_empty() {
        return (None, 0.0, "no templates".into());
    }
    let (mut best, mut best_score) = (None, 0.0);
    for template in templates {
        if !py::truthy(&template["dag"]["nodes"]) {
            continue;
        }
        let stored = normalize_tokens(&py::str_or_empty(&template["intent"]));
        let mut stored_key = py::str_or_empty(&template["intent_key"]);
        if stored_key.is_empty() {
            stored_key = key_of(&stored);
        }
        if stored_key == key {
            return (Some(template), 1.0, "exact intent key".into());
        }
        let score = similarity(&words, &stored);
        if score > best_score {
            (best, best_score) = (Some(template), score);
        }
    }
    if best.is_some() && best_score >= threshold {
        let why = format!("overlap {best_score:.2} >= {threshold:.2}");
        return (best, best_score, why);
    }
    let why = format!("below threshold ({best_score:.2} < {threshold:.2})");
    (None, best_score, why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ASKED: &str =
        "search the web for the latest linux kernel CVEs and summarise the top three";

    #[test]
    fn a_key_ignores_order_case_and_function_words() {
        assert_eq!(intent_key(ASKED), "7ab9c6f6115a49fc");
        assert_eq!(
            intent_key("Summarise the TOP three: latest linux kernel CVEs -- search the web!"),
            "7ab9c6f6115a49fc"
        );
        assert_eq!(intent_key("Öffne ÄB café_1 K-9"), "37ddad311361aa00");
        assert_eq!(intent_key("what is the of and"), "");
    }

    #[test]
    fn only_a_close_enough_template_with_nodes_matches() {
        let dag = json!({"nodes": [{"id": 1, "tool": "web_search"}]});
        let stored = [
            json!({"intent": ASKED, "intent_key": intent_key(ASKED), "dag": {}}),
            json!({"intent": ASKED, "dag": dag}),
        ];
        let partly = "search the web for linux kernel CVEs";
        for (text, threshold, hit, score, why) in [
            (ASKED, 0.85, true, 1.0, "exact intent key"),
            (
                partly,
                0.85,
                false,
                5.0 / 9.0,
                "below threshold (0.56 < 0.85)",
            ),
            (partly, 0.5, true, 5.0 / 9.0, "overlap 0.56 >= 0.50"),
            ("the and of", 0.5, false, 0.0, "empty intent"),
            (
                "bicycle price",
                0.0,
                false,
                0.0,
                "below threshold (0.00 < 0.00)",
            ),
        ] {
            let (found, got, said) = match_template(text, &stored, threshold);
            assert_eq!(
                (found.is_some(), got, said.as_str()),
                (hit, score, why),
                "{text}"
            );
        }
        assert_eq!(match_template(ASKED, &[], 0.5).2, "no templates");
    }
}
