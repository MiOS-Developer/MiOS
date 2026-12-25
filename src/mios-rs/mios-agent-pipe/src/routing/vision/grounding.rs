// AI-hint: Takes the sections, list items and table rows out of a web answer whose names, versions or titles the fetched pages do not contain.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision.py, src/mios-rs/mios-agent-pipe/src/routing/native_loop_step.rs, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use super::{regex, splitlines};
use crate::{
    py,
    routing::native_loop_step::{entity_tokens, norm},
};
use regex::Regex;
use std::{iter, sync::LazyLock};

static LIST_ITEM: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*(?:\d+[.)]|[-*•])\s+"));
static TABLE_ROW: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*\|.*\|\s*$"));
static TABLE_RULE: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*\|[\s:\-|]+\|\s*$"));
static BOLD: LazyLock<Regex> = LazyLock::new(|| regex(r"\*\*([^*\n]{2,120})\*\*"));
static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| regex(r"\W+"));
static VERSION: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)v\d+\.\d+(?:\.\d+)*|\d+\.\d+\.\d+"));
/// A blank line, or the start of a heading.
static SECTION: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)\n\s*\n|^[ \t]*#{1,6}\s"));

struct Sources<'a> {
    /// `norm` of what the tools returned.
    text: &'a str,
    min_entities: i64,
    ground_min: f64,
}

impl Sources<'_> {
    fn support(&self, chunk: &str) -> bool {
        if self.lack_version(chunk) {
            return false;
        }
        let names = entity_tokens(chunk);
        if names.is_empty() || (names.len() as i64) < self.min_entities {
            return true;
        }
        let known = names.iter().filter(|name| {
            let name = norm(name);
            !name.trim().is_empty() && self.text.contains(name.trim())
        });
        known.count() as f64 / names.len() as f64 >= self.ground_min
    }

    /// `support` for a list item or table row, whose bold title must be in the sources too.
    fn support_item(&self, chunk: &str) -> bool {
        !self.lack_bold_title(chunk) && self.support(chunk)
    }

    fn lack_version(&self, chunk: &str) -> bool {
        // Checked here and not by lookaround, whose engine stalls on a very long text.
        let joins = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.');
        let mut at = 0;
        while let Some(found) = VERSION.find_at(chunk, at) {
            if chunk[..found.start()].ends_with(joins) || chunk[found.end()..].starts_with(joins) {
                at = found.start()
                    + chunk[found.start()..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                continue;
            }
            at = found.end();
            let version = found.as_str().to_lowercase();
            let version = SEPARATORS.replace_all(version.trim_start_matches('v'), " ");
            if !version.trim().is_empty() && !self.text.contains(version.trim()) {
                return true;
            }
        }
        false
    }

    fn lack_bold_title(&self, chunk: &str) -> bool {
        let Some(title) = BOLD.captures(chunk).and_then(|found| found.get(1)) else {
            return false;
        };
        let title = norm(title.as_str());
        let words: Vec<&str> = title
            .split_whitespace()
            .filter(|word| py::len(word) >= 3 && !word.chars().all(char::is_numeric))
            .collect();
        let known = words
            .iter()
            .filter(|word| self.text.split(' ').any(|have| have == **word));
        !words.is_empty() && (known.count() as f64 / words.len() as f64) < 0.5
    }
}

/// The answer without what the sources do not support, and whether anything was taken out.
/// An answer with too few names to judge is kept.
pub(super) fn ground_web_text(
    answer: &str,
    corpus: &str,
    min_entities: i64,
    ground_min: f64,
) -> (String, bool) {
    let corpus = norm(corpus);
    if corpus.trim().is_empty() || answer.trim().is_empty() {
        return (answer.to_owned(), false);
    }
    let sources = Sources {
        text: &corpus,
        min_entities,
        ground_min,
    };
    let (mut kept, mut stripped, mut from) = (Vec::new(), false, 0);
    let mut at = 0;
    let cuts = iter::from_fn(|| {
        let found = SECTION.find_at(answer, at)?;
        let blank = found.as_str().starts_with('\n');
        // A heading is not taken away, only cut before.
        let end = if blank { found.end() } else { found.start() };
        at = if blank { end } else { end + 1 };
        Some((found.start(), end))
    })
    .chain(iter::once((answer.len(), answer.len())));
    for (start, end) in cuts {
        let section = &answer[from..start];
        from = end;
        if section.trim().is_empty() {
            continue;
        }
        let lines = splitlines(section);
        let block = if lines.iter().filter(|line| TABLE_ROW.is_match(line)).count() >= 3
            && lines.iter().any(|line| TABLE_RULE.is_match(line))
        {
            table(&sources, &lines, &mut stripped)
        } else if lines.iter().any(|line| LIST_ITEM.is_match(line)) {
            list(&sources, &lines, &mut stripped)
        } else if sources.support(section) {
            Some(section.to_owned())
        } else {
            stripped = true;
            None
        };
        kept.extend(
            block
                .map(|block| block.trim().to_owned())
                .filter(|block| !block.is_empty()),
        );
    }
    if stripped {
        (kept.join("\n\n").trim().to_owned(), true)
    } else {
        (answer.to_owned(), false)
    }
}

/// None when no row is left. A table's header goes with its first kept row.
fn table(sources: &Sources, lines: &[&str], stripped: &mut bool) -> Option<String> {
    let (mut kept, mut header, mut in_body) = (Vec::new(), Vec::new(), false);
    let (mut seen, mut left) = (false, false);
    for line in lines {
        if TABLE_RULE.is_match(line) {
            in_body = true;
            header.push(*line);
        } else if !TABLE_ROW.is_match(line) {
            in_body = false;
            header.clear();
            kept.push(*line);
        } else if !in_body {
            header.push(*line);
        } else {
            seen = true;
            if sources.support_item(line) {
                kept.append(&mut header);
                kept.push(*line);
                left = true;
            } else {
                *stripped = true;
            }
        }
    }
    (left || !seen).then(|| kept.join("\n"))
}

/// None when no item is left: its introduction goes too. Indented lines belong to the item above them.
fn list(sources: &Sources, lines: &[&str], stripped: &mut bool) -> Option<String> {
    let (mut kept, mut item): (Vec<String>, Vec<&str>) = (Vec::new(), Vec::new());
    let mut left = false;
    for line in lines.iter().map(Some).chain(iter::once(None)) {
        let starts = line.is_some_and(|line| LIST_ITEM.is_match(line));
        let continues = !item.is_empty()
            && line.is_some_and(|line| line.starts_with("  ") || line.starts_with('\t'));
        if (starts || !continues) && !item.is_empty() {
            let text = item.join("\n");
            item.clear();
            if sources.support_item(&text) {
                kept.push(text);
                left = true;
            } else {
                *stripped = true;
            }
        }
        match line {
            Some(line) if starts || continues => item.push(line),
            Some(line) => kept.push((*line).to_owned()),
            None => {}
        }
    }
    left.then(|| kept.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_items_rows_and_versions_are_taken_out() {
        const CORPUS: &str = r#"{"results": [{"title": "Crimson Desert Launches With Stunning Visuals in 2026", "url": "https://news.example/crimson-desert", "content": "Pearl Abyss released Crimson Desert in March 2026 with photorealistic foliage."}]}"#;
        let list = "Here are realistic graphics releases:\n\
            1. **Crimson Desert** (2026) — photorealistic visuals by Pearl Abyss.\n\
            2. **Cyber Maneuver 2026** — futuristic shooter from Orbital Labs.\n\
            3. **Star Wars Galaxy of Realism** — new 2026 LucasArts engine showcase.";
        let table = "| Game | Release |\n| --- | --- |\n\
            | **Crimson Desert** | March 2026 — https://news.example/crimson-desert |\n\
            | **Resident Evil Village** – listed in Crimson Desert Launches With Stunning Visuals in 2026 | https://news.example/crimson-desert |\n\
            | Starfield The Lost Coast | Early 2026 |\n";
        let version = "BeamNG.drive latest version is v1.38.0 on Steam.";
        let page = "BeamNG.drive on Steam store page";
        let with_version = format!("{page}, version 1.38.0");
        for (label, text, corpus, names, lines, stripped) in [
            ("a list", list, CORPUS, 3, 2, true),
            ("a table", table, CORPUS, 3, 3, true),
            ("a version the page lacks", version, page, 3, 0, true),
            (
                "a version the page has",
                version,
                &with_version,
                3,
                1,
                false,
            ),
            // Nothing to judge is no fault, whatever the limit.
            ("nothing to judge", "all fine", page, 0, 1, false),
        ] {
            let kept = text.lines().take(lines).collect::<Vec<_>>().join("\n");
            assert_eq!(
                ground_web_text(text, corpus, names, 0.34),
                (kept, stripped),
                "{label}"
            );
        }
        let long = format!("a\n{}b\n\n# Title\nv1.38.0x v1.38.1", " ".repeat(500_000));
        assert!(!ground_web_text(&long, page, 3, 0.34).0.contains("Title"));
    }
}
