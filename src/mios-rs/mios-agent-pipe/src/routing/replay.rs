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

    #[test]
    fn a_request_finds_the_template_of_the_same_intent() {
        let asked = "search the web for the latest linux kernel CVEs and summarise the top three";
        let key = "7ab9c6f6115a49fc";
        // Order, case, punctuation and function words do not count.
        for same in [
            asked,
            "summarise the top three latest linux kernel CVEs and search the web",
            "SEARCH the WEB for the LATEST, linux kernel CVEs -- and summarise the top three!",
            "Summarise the TOP three: latest linux kernel CVEs -- search the web!",
        ] {
            assert_eq!(intent_key(same), key, "{same}");
        }
        for (other, expected) in [
            ("Öffne ÄB café_1 K-9", "37ddad311361aa00"),
            ("what is the weather in Paris tomorrow", "47b4c48bfb34b533"),
            ("what is the of and", ""),
            ("", ""),
        ] {
            assert_eq!(intent_key(other), expected, "{other}");
        }
        let words = normalize_tokens("the beta alpha beta");
        assert_eq!(Vec::from_iter(words), ["alpha", "beta"]);
        for (a, b, expected) in [
            ("alpha beta", "beta alpha", 1.0),
            ("alpha", "beta", 0.0),
            ("", "", 0.0),
            ("alpha", "", 0.0),
            ("alpha beta", "beta gamma", 1.0 / 3.0),
        ] {
            let score = similarity(&normalize_tokens(a), &normalize_tokens(b));
            assert_eq!(score, expected, "{a} / {b}");
        }

        let dag = json!({"nodes": [{"id": 1, "tool": "web_search"}]});
        let keyed = json!({"intent": asked, "intent_key": key, "dag": dag});
        let empty = json!({"intent": asked, "intent_key": key, "dag": {}});
        let unkeyed = json!({"intent": asked, "dag": dag});
        let partly = "search the web for linux kernel CVEs";
        let bicycle = "what is the price of a bicycle in Amsterdam";
        let table = json!([
            {"asks": asked, "of": [keyed], "at": 0.85, "gets": [keyed, 1.0, "exact intent key"]},
            {"asks": asked, "of": [empty, unkeyed], "at": 0.85, "gets": [unkeyed, 1.0, "exact intent key"]},
            {"asks": asked, "of": [empty], "at": 0.85, "gets": [null, 0.0, "below threshold (0.00 < 0.85)"]},
            {"asks": partly, "of": [keyed], "at": 0.85, "gets": [null, 5.0 / 9.0, "below threshold (0.56 < 0.85)"]},
            {"asks": partly, "of": [empty, unkeyed], "at": 0.85, "gets": [null, 5.0 / 9.0, "below threshold (0.56 < 0.85)"]},
            {"asks": partly, "of": [keyed], "at": 0.5, "gets": [keyed, 5.0 / 9.0, "overlap 0.56 >= 0.50"]},
            {"asks": partly, "of": [empty, unkeyed], "at": 0.5, "gets": [unkeyed, 5.0 / 9.0, "overlap 0.56 >= 0.50"]},
            {"asks": partly, "of": [keyed], "at": 5.0 / 9.0, "gets": [keyed, 5.0 / 9.0, "overlap 0.56 >= 0.56"]},
            {"asks": bicycle, "of": [keyed], "at": 0.85, "gets": [null, 0.0, "below threshold (0.00 < 0.85)"]},
            {"asks": bicycle, "of": [unkeyed], "at": 0.0, "gets": [null, 0.0, "below threshold (0.00 < 0.00)"]},
            {"asks": "the and of", "of": [unkeyed], "at": 0.5, "gets": [null, 0.0, "empty intent"]},
            {"asks": "", "of": [keyed], "at": 0.85, "gets": [null, 0.0, "empty intent"]},
            {"asks": asked, "of": [], "at": 0.5, "gets": [null, 0.0, "no templates"]},
        ]);
        for case in table.as_array().unwrap() {
            let stored = case["of"].as_array().unwrap();
            let threshold = case["at"].as_f64().unwrap();
            let got = match_template(&py::str(&case["asks"]), stored, threshold);
            assert_eq!(json!(got), case["gets"], "{case}");
        }
    }
}
