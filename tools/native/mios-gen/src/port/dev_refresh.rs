// AI-hint: Workspace refresh for `just artifact`: the legacy Markdown journal to JSON lines, and the editor's font into .ai-environment.json.
// AI-related: automation/ai-bootstrap.sh, tools/native/mios-gen/src/pyfmt.rs
use super::support::{self, space};
use crate::pyfmt::{dumps, json_string};
use regex::Regex;
use serde_json::Value;
use std::path::Path;
use std::process::Command;

pub const TOOLS: &[super::Tool] = &[
    ("journal-sync.py", |_| report(sync_journal(Path::new("")))),
    ("refresh-env.py", |_| {
        report(now().and_then(|now| refresh_env(Path::new(""), &now)))
    }),
];

const JOURNAL: &str = "specs/memory/2026-04-26-Artifact-MEM-001-Journal.md";
const JSONL: &str = "usr/share/mios/memory/v1.jsonl";
const ENVIRONMENT: &str = ".ai-environment.json";
const EDITOR: &str = ".vscode/settings.json";

fn report(done: Result<(), String>) -> i32 {
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// A text file, with any line ending read as a newline.
fn text(path: &Path) -> Result<String, String> {
    Ok(support::text(path)?
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

fn save(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// One JSON line for each `[date] [AI:agent]` entry of the journal.
fn entries(journal: &str) -> Result<Vec<String>, regex::Error> {
    let heading = Regex::new(r"(?:###?[\s\x1c-\x1f]+)?\[(\d{4}-\d{2}-\d{2}.*?)\] \[(AI:.*?)\]")?;
    let field = |name| Regex::new(&format!(r"(?is)\*? \*\*{name}:\*\* (.*?)(?:\n\* |$)"));
    let [thought, discovery, result, action, learning] = [
        field("THOUGHT")?,
        field("DISCOVERY")?,
        field("RESULT")?,
        field("ACTION")?,
        field("LEARNING")?,
    ];
    let step = Regex::new(r"\d+\. |\* ")?;
    let list = |items: Vec<&str>| {
        let items: Vec<_> = items.into_iter().map(json_string).collect();
        format!("[{}]", items.join(", "))
    };
    let filled = |item: &&str| !item.is_empty();

    let found: Vec<_> = heading.captures_iter(journal).collect();
    let starts = found.iter().filter_map(|c| c.get(0)).map(|m| m.start());
    let ends = starts.skip(1).chain([journal.len()]);
    let line = |(head, end): (&regex::Captures, usize)| {
        let part = |n| head.get(n).map_or("", |m| m.as_str()).trim_matches(space);
        let start = head.get(0).map_or(end, |m| m.end());
        let body = journal[start..end].trim_matches(space);
        let of = |field: &Regex| {
            let found = field.captures(body).and_then(|c| c.get(1));
            found.map_or("", |m| m.as_str().trim_matches(space))
        };
        let steps = step.split(of(&action)).map(|s| s.trim_matches(space));
        format!(
            "{{\"version\": \"1.0\", \"timestamp\": {}, \"agent\": {}, \
             \"metadata\": {{\"type\": \"log\", \"format\": \"structured-episodic\"}}, \
             \"data\": {{\"thought\": {}, \"actions\": {}, \"learnings\": {}, \
             \"discovery\": {}, \"result\": {}, \"raw_body\": {}}}}}\n",
            json_string(part(1)),
            json_string(part(2)),
            json_string(of(&thought)),
            list(steps.filter(filled).collect()),
            list([of(&learning)].into_iter().filter(filled).collect()),
            json_string(of(&discovery)),
            json_string(of(&result)),
            json_string(body),
        )
    };
    Ok(found.iter().zip(ends).map(line).collect())
}

fn sync_journal(root: &Path) -> Result<(), String> {
    println!(" Syncing Legacy Journal to API-Native JSONL (Deep Scan)...");
    let journal = root.join(JOURNAL);
    let lines = match journal.exists() {
        true => entries(&text(&journal)?).map_err(|e| e.to_string())?,
        false => Vec::new(),
    };
    save(&root.join(JSONL), &lines.concat())?;
    println!("[ok] Exported {} entries to {JSONL}", lines.len());
    Ok(())
}

/// The local time, to the microsecond.
fn now() -> Result<String, String> {
    let out = Command::new("date")
        .arg("+%Y-%m-%dT%H:%M:%S.%6N")
        .output()
        .map_err(|e| format!("date: {e}"))?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()),
        false => Err(format!(
            "date: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

fn refresh_env(root: &Path, now: &str) -> Result<(), String> {
    let path = root.join(ENVIRONMENT);
    if !path.exists() {
        println!(" {ENVIRONMENT} not found.");
        return Ok(());
    }
    let mut data: Value =
        serde_json::from_str(&text(&path)?).map_err(|e| format!("{ENVIRONMENT}: {e}"))?;
    let editor = root.join(EDITOR);
    if editor.exists() {
        let settings = text(&editor)?;
        let settings: Vec<_> = settings
            .lines()
            .filter(|line| {
                let line = line.trim_matches(space);
                !line.starts_with("//") && !line.starts_with('_')
            })
            .collect();
        match serde_json::from_str::<Value>(&settings.join("\n")) {
            Ok(settings) => {
                let settings = settings
                    .as_object()
                    .ok_or_else(|| format!("{EDITOR}: not an object"))?;
                for (from, to) in [
                    ("editor.fontFamily", "monospace"),
                    ("editor.fontSize", "size"),
                ] {
                    let font = data
                        .pointer_mut(&format!("/aesthetic_preferences/fonts/{to}"))
                        .ok_or_else(|| {
                            format!("{ENVIRONMENT}: no aesthetic_preferences.fonts.{to}")
                        })?;
                    if let Some(value) = settings.get(from) {
                        *font = value.clone();
                    }
                }
                println!("[ok] Refreshed aesthetic preferences from {EDITOR}");
            }
            Err(e) => println!("[!] Warning: Could not parse {EDITOR}: {e}"),
        }
    }
    let object = data
        .as_object_mut()
        .ok_or_else(|| format!("{ENVIRONMENT}: not an object"))?;
    object.insert("last_refresh".into(), now.into());
    save(&path, &dumps(&data))?;
    println!("[ok] {ENVIRONMENT} updated and cloned as latest.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, name: &str, text: &str) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn the_journal_becomes_json_lines() {
        let entry = |time: &str, agent: &str, rest: &str| {
            format!(
                "{{\"version\": \"1.0\", \"timestamp\": \"{time}\", \"agent\": \"{agent}\", \
                 \"metadata\": {{\"type\": \"log\", \"format\": \"structured-episodic\"}}, \
                 \"data\": {{{rest}}}}}\n"
            )
        };
        let full =
            "## [2026-04-26 10:00] [AI:one]\r\n* **THOUGHT:** a\r\nb\r\n* **Action:** 1. x 2. y\n\
                    * **LEARNING:** \u{e9}\n* **RESULT:** \"ok\"\n";
        for (journal, want) in [
            ("no entries [2026-04-26] [Human]\n", String::new()),
            (
                &*format!("Preface\n{full}[2026-04-27] [AI:two]\n"),
                entry(
                    "2026-04-26 10:00",
                    "AI:one",
                    r#""thought": "a\nb", "actions": ["x", "y"], "learnings": ["\u00e9"], "discovery": "", "result": "\"ok\"", "raw_body": "* **THOUGHT:** a\nb\n* **Action:** 1. x 2. y\n* **LEARNING:** \u00e9\n* **RESULT:** \"ok\"""#,
                ) + &entry(
                    "2026-04-27",
                    "AI:two",
                    r#""thought": "", "actions": [], "learnings": [], "discovery": "", "result": "", "raw_body": """#,
                ),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            put(dir.path(), JOURNAL, journal);
            assert!(sync_journal(dir.path()).unwrap_err().contains(JSONL));
            put(dir.path(), JSONL, "stale\n");
            sync_journal(dir.path()).unwrap();
            assert_eq!(text(&dir.path().join(JSONL)).unwrap(), want);
        }
    }

    #[test]
    fn the_editor_font_reaches_the_environment() {
        const BEFORE: &str = r#"{"last_refresh": "", "aesthetic_preferences": {"fonts": {"monospace": "A", "size": 12.0}}}"#;
        let after = |font: &str, size: &str| {
            Ok(format!(
                "{{\n  \"last_refresh\": \"now\",\n  \"aesthetic_preferences\": {{\n    \"fonts\": {{\n      \
                 \"monospace\": \"{font}\",\n      \"size\": {size}\n    }}\n  }}\n}}"
            ))
        };
        for (environment, editor, want) in [
            (BEFORE, None, after("A", "12.0")),
            (
                BEFORE,
                Some("{\n  // note\n  _x\n  \"editor.fontFamily\": \"\u{e9}\"\n}"),
                after("\\u00e9", "12.0"),
            ),
            (BEFORE, Some("{\"editor.fontSize\": 9}"), after("A", "9")),
            (
                BEFORE,
                Some("{\"editor.fontSize\": 9,}"),
                after("A", "12.0"),
            ),
            (
                BEFORE,
                Some("[]"),
                Err(".vscode/settings.json: not an object"),
            ),
            ("{}", None, Ok("{\n  \"last_refresh\": \"now\"\n}".into())),
            (
                "{}",
                Some("{}"),
                Err(".ai-environment.json: no aesthetic_preferences.fonts.monospace"),
            ),
            ("[]", None, Err(".ai-environment.json: not an object")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(ENVIRONMENT);
            refresh_env(dir.path(), "now").unwrap();
            assert!(!path.exists());
            put(dir.path(), ENVIRONMENT, environment);
            if let Some(editor) = editor {
                put(dir.path(), EDITOR, editor);
            }
            let done = refresh_env(dir.path(), "now");
            assert_eq!(done, want.as_ref().map(drop).map_err(|e| e.to_string()));
            let want = want.unwrap_or_else(|_| environment.into());
            assert_eq!(text(&path).unwrap(), want);
        }
    }
}
