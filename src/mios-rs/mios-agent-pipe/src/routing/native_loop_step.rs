// AI-hint: Checks on a finished answer: whether it says nothing, and whether it claims tool output or names that no source shows.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop_step.py, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use crate::{
    app::App,
    kernel::config::{cfg_num, env_str},
    py, warning,
};
use regex::Regex;
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock},
};

/// True for an empty answer and for one that only says it has no information.
pub fn is_punt(out: &str) -> bool {
    static FACT: LazyLock<Regex> = LazyLock::new(|| pattern(r"\[\d+\]|\b20\d\d\b|\b\d{3,}\b"));
    const MARKERS: [&str; 18] = [
        "no specific",
        "no information",
        "no data",
        "not available",
        "provided context",
        "cannot provide",
        "i cannot",
        "unable to",
        "no relevant",
        "i do not have enough",
        "don't have enough",
        "would you like me to",
        "rephrase the search",
        "search again",
        "no direct information",
        "not present in the current context",
        "don't have access",
        "do not have access",
    ];
    let text = out.trim().to_lowercase();
    text.is_empty()
        || MARKERS.iter().any(|marker| text.contains(marker))
            && !FACT.is_match(&text)
            && py::len(&text) <= 600
}

#[allow(clippy::expect_used)] // the patterns are constants, and the tests use every one
pub(super) fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a valid pattern")
}

/// `MIOS_VERITY_ANTIFAB_ENABLE`: whether made-up sections are taken out of answers from the web.
pub fn antifab_enable(app: &Arc<App>) -> bool {
    !matches!(
        env_str(app, "MIOS_VERITY_ANTIFAB_ENABLE", "true")
            .trim()
            .to_lowercase()
            .as_str(),
        "false" | "0" | "no" | "off"
    )
}

/// A section with fewer names than this is not judged.
pub fn antifab_min_entities(app: &Arc<App>) -> i64 {
    cfg_num(app, &Value::Null, "MIOS_VERITY_ANTIFAB_MIN_ENTITIES", "", 3)
}

/// The share of a section's names that the sources must contain.
pub fn antifab_ground_min(app: &Arc<App>) -> f64 {
    cfg_num(
        app,
        &Value::Null,
        "MIOS_VERITY_ANTIFAB_GROUND_MIN",
        "",
        0.34,
    )
}

/// The answer without tool evidence the model made up. With `surfaced_raw_evidence`, blocks that match a
/// role "tool" message of `messages` (Python's `m2`, a JSON array) stay. Unchanged when `enable` is false.
pub fn guard_fabricated_execution(
    ans: &str,
    surfaced_raw_evidence: bool,
    messages: &Value,
    enable: bool,
) -> String {
    static EVIDENCE: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?s)(🤝[^\n]*output.*?)(\n\n|\z)"));
    static SUCCESS: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r#"\{[^{}]*"success"\s*:\s*true[^{}]*"tool"\s*:\s*"[^"]+"[^{}]*\}"#)
    });
    static TOOL: LazyLock<Regex> = LazyLock::new(|| pattern(r#""tool"\s*:\s*"([^"]+)""#));
    if ans.is_empty() || !enable {
        return ans.to_owned();
    }
    let kept: Cow<str> = if surfaced_raw_evidence {
        let real: HashMap<String, String> = messages
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == "tool")
            .map(|message| {
                (
                    py::str(&message["name"]),
                    py::str_or_empty(&message["content"]),
                )
            })
            .collect();
        SUCCESS.replace_all(ans, |found: &regex::Captures| {
            let block = &found[0];
            let output = TOOL.captures(block).and_then(|tool| real.get(&tool[1]));
            match output {
                Some(output) if output.contains(block.trim()) => block.to_owned(),
                _ => String::new(),
            }
        })
    } else {
        let without = EVIDENCE.replace_all(ans, "$2");
        Cow::Owned(SUCCESS.replace_all(&without, "").into_owned())
    };
    if kept == ans {
        return ans.to_owned();
    }
    warning!("native-loop: took made-up tool evidence out of the answer");
    kept.trim().to_owned()
}

/// Case-folded, with every run of non-word characters as one space.
pub fn norm(s: &str) -> String {
    // Python's \w, which has no combining marks.
    static OTHER: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^\p{L}\p{N}_]+"));
    let mut folded = String::with_capacity(s.len());
    for c in OTHER.replace_all(s, " ").chars() {
        if c == 'ı' {
            folded.push(c);
            continue;
        }
        // Down, up and down again is full case folding: "ß" and "ẞ" become "ss".
        folded.extend(
            c.to_lowercase()
                .flat_map(char::to_uppercase)
                .flat_map(char::to_lowercase),
        );
    }
    folded
}

/// Hosts, tokens with a digit, and capitalised words.
pub fn entity_tokens(text: &str) -> HashSet<String> {
    // Python's \b, where a combining mark is no part of a word, comes from what a match must begin and end with.
    static HOST: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"[\p{L}\p{N}_][\p{L}\p{N}_-]*(?:\.[\p{L}\p{N}_-]+)*\.[\p{L}\p{N}_-]*[\p{L}\p{N}_]")
    });
    static TOP_LEVEL: LazyLock<Regex> = LazyLock::new(|| pattern(r"\.[\p{L}\p{Nl}\p{No}]{2,}$"));
    static NUMBER: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"[\p{L}\p{N}_]*\d(?:[\p{L}\p{N}_.]*[\p{L}\p{N}_])?"));
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"[\p{L}\p{Nl}\p{No}][\p{L}\p{N}_'’-]*"));
    let hosts = HOST
        .find_iter(text)
        .filter(|host| TOP_LEVEL.is_match(host.as_str()));
    let names = WORD.find_iter(text).filter(|word| {
        let word = word.as_str();
        word.starts_with(char::is_uppercase)
            || word.contains(char::is_uppercase) && !word.contains(char::is_lowercase)
    });
    hosts
        .chain(NUMBER.find_iter(text))
        .chain(names)
        .map(|token| token.as_str().to_owned())
        .collect()
}

/// `ans` cut at blank lines and before Markdown headings, without the blank pieces.
fn sections(ans: &str) -> Vec<&str> {
    static BREAK: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?m)\n\s*\n|^[ \t]*#{1,6}\s"));
    let (mut parts, mut from, mut at) = (Vec::new(), 0, 0);
    while let Some(found) = BREAK.find_at(ans, at) {
        parts.push(&ans[from..found.start()]);
        // A heading starts the next section; a blank line belongs to neither.
        let heading = !found.as_str().starts_with('\n');
        from = if heading { found.start() } else { found.end() };
        at = found.end();
        if heading {
            // The white space after the marks may begin a blank line.
            at -= found.as_str().chars().next_back().map_or(0, char::len_utf8);
        }
    }
    parts.push(&ans[from..]);
    parts.retain(|part| !part.trim().is_empty());
    parts
}

/// `ans` without the sections whose names are mostly missing from `corpus`, with `note` after what is left.
/// Unchanged when there is no corpus, nothing goes, or nothing would be left.
pub fn guard_entity_grounding(
    ans: &str,
    corpus: &str,
    min_entities: i64,
    ground_min: f64,
    note: &str,
) -> String {
    let corpus = norm(corpus);
    if corpus.trim().is_empty() {
        return ans.to_owned();
    }
    let all = sections(ans);
    let grounded = |section: &&str| {
        let names = entity_tokens(section);
        if (names.len() as i64) < min_entities {
            return true;
        }
        let found = names.iter().filter(|name| {
            let name = norm(name);
            !name.trim().is_empty() && corpus.contains(name.trim())
        });
        // No names at all (a limit of 0 or less): nothing speaks against the section.
        let made_up = (found.count() as f64 / names.len() as f64) < ground_min;
        names.is_empty() || !made_up
    };
    let kept: Vec<&str> = all
        .iter()
        .copied()
        .filter(grounded)
        .map(str::trim)
        .collect();
    if kept.is_empty() || kept.len() == all.len() {
        return ans.to_owned();
    }
    warning!("native-loop: took sections without a source out of the answer");
    format!("{}\n\n{note}", kept.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Only what a tool said or a source shows stays in an answer.
    #[test]
    fn an_answer_keeps_only_what_is_backed() {
        // A punt says nothing, unless it names a fact.
        for (answer, punt) in [
            ("  ", true),
            ("No information was found.", true),
            ("No information before 2026 [1]", false),
            ("fine", false),
        ] {
            assert_eq!(is_punt(answer), punt, "{answer}");
        }

        // Tool output that no tool wrote is taken out.
        let made_up = "Here are the games installed on your system:\n\n🤝 apps output (truncated for brevity):\n\
            {\"success\": true, \"tool\": \"apps\", \"apps\": [{\"name\": \"example-app-1\"}]}";
        let guard = |answer: &str, raw, messages: &Value| {
            guard_fabricated_execution(answer, raw, messages, true)
        };
        let kept = guard(made_up, false, &json!([]));
        assert!(kept.starts_with("Here are the games installed"), "{kept}");
        assert!(
            !kept.contains('🤝') && !kept.contains("example-app"),
            "{kept}"
        );
        assert_eq!(
            guard_fabricated_execution(made_up, false, &json!([]), false),
            made_up
        );

        let real = r#"{"success": true, "tool": "open_app", "pid": 4242}"#;
        let messages = json!([{"role": "tool", "name": "open_app", "content": real}]);
        assert_eq!(guard(real, true, &messages).trim(), real);
        let other = real.replace("4242", "9999");
        assert!(!guard(&other, true, &messages).contains("9999"));

        // Names and numbers are what a source must show.
        assert_eq!(
            norm("STRASSE Straße, İx e\u{301}t ﬁn"),
            "strasse strasse i\u{307}x e t fin"
        );
        let text = "Kari met Ola's team at news.example.com in 2026 with 日本 v1.2 foo.py the";
        let mut found: Vec<String> = entity_tokens(text).into_iter().collect();
        found.sort();
        assert_eq!(
            found,
            [
                "2026",
                "Kari",
                "Ola's",
                "foo.py",
                "news.example.com",
                "v1.2"
            ]
        );
        // A word ends before a combining mark.
        let text =
            "2031में e\u{301}2031 -foo.com- a-b.c--d.io. x..y.z 1.2.3... v.1 a.b.-- 12.\u{301} _5_";
        let mut found: Vec<String> = entity_tokens(text).into_iter().collect();
        found.sort();
        assert_eq!(
            found,
            [
                "1",
                "1.2.3",
                "12",
                "2031",
                "2031म",
                "_5_",
                "a-b.c--d.io",
                "foo.com"
            ]
        );

        // Only a section without a source is taken out.
        let corpus = "In 2024, notable releases included Prince of Persia: The Lost Crown, a Metroidvania from \
            Ubisoft Montpellier, and Eiyuden Chronicle: Hundred Heroes. Source: Polygon.";
        let real = "## Notable 2024 Games\n\nPrince of Persia: The Lost Crown launched in January 2024, and Eiyuden \
            Chronicle: Hundred Heroes followed. Both were widely covered by Polygon.";
        let made_up = "## Major 2025 Announcements\n\nStarfield Shattered Space DLC, FIFA 26, and a God of War \
            Ragnarok expansion were unveiled, according to IGN.";
        let both = format!("{real}\n\n{made_up}");
        let guard =
            |answer: &str, corpus: &str| guard_entity_grounding(answer, corpus, 3, 0.34, "(note)");
        let kept = guard(&both, corpus);
        assert!(
            kept.contains("Eiyuden Chronicle") && kept.ends_with("(note)"),
            "a section without a source: {kept}"
        );
        assert!(
            !kept.contains("Starfield") && !kept.contains("FIFA 26"),
            "{kept}"
        );
        assert_eq!(guard(real, corpus), real);
        assert_eq!(guard(&both, ""), both);
        let no_capitals = "## 概要\n\nこれは日本語のテキストです。\n\n## 続き\n\nもっと日本語。";
        assert_eq!(guard(no_capitals, corpus), no_capitals);
    }
}
