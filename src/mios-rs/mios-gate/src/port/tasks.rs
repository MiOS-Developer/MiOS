// AI-hint: Task-plane gates over the frozen lists tasks.jsonl keeps: TASKS.md table/section status parity, the AGY task schema, and task heading and Dep resolution.
use super::support::{at, repr, repr_list, ssot, text, text_lossy, Check, SSOT};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

pub const CHECKS: &[super::Named] = &[
    ("status-parity", |ctx| {
        status_parity(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("schema", |ctx| {
        schema(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("agy", |ctx| {
        agy(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const TASKS: &str = "TASKS.md";
const AGY_TASKS: &str = "AGY-TASKS.md";
/// A typed task id, capturing its number. Numbers stay text: they have no leading zero.
const TASK: &str = "task_([1-9][0-9]*)";
const CLOSED: [&str; 4] = ["done", "done-by-code", "completed", "retired"];
const UNFINISHED: [&str; 8] = [
    "planned",
    "planned/unverified",
    "in-progress",
    "pending",
    "partial",
    "open",
    "blocked",
    "built-gated-off",
];
const REQUIRED: [&str; 8] = [
    "Goal",
    "What+How",
    "Where",
    "Verify",
    "Do NOT",
    "Done When",
    "Why",
    "Dep",
];

fn re(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// Orders task numbers by value.
fn by_value(number: &str) -> (usize, &str) {
    (number.len(), number)
}

/// Line ends as Python's text mode reads them.
fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Python's `str.splitlines()`.
fn lines(text: &str) -> Vec<String> {
    let text = newlines(text);
    let ends = |c| {
        matches!(
            c,
            '\n' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    text.split_terminator(ends).map(str::to_owned).collect()
}

/// Every record of the task store, or None for a fixture root without one.
fn records(root: &Path) -> Result<Option<Vec<Value>>, String> {
    if !root.join(SSOT).exists() {
        return Ok(None);
    }
    let ssot = ssot(root)?;
    for key in ["tasks", "tasks.store"] {
        if at(&ssot, key).is_some_and(|v| !v.is_table()) {
            return Err(format!("mios.toml [{key}] is not a table"));
        }
    }
    let Some(path) = at(&ssot, "tasks.store.path") else {
        return Ok(None);
    };
    let path = path
        .as_str()
        .ok_or("mios.toml [tasks.store].path is not a string")?;
    let store = root.join(path);
    if !store.is_file() {
        return Ok(None);
    }
    let parse = |(i, line): (usize, &str)| {
        let bad = |why: String| format!("{}:{}: {why}", store.display(), i + 1);
        let record: Value =
            serde_json::from_str(line).map_err(|e| bad(format!("invalid JSON: {e}")))?;
        let provenance = &record["provenance"];
        let sources = &provenance["sources"];
        if record.is_object()
            && (provenance.is_null() || provenance.is_object())
            && (sources.is_null() || sources.is_array())
        {
            Ok(record)
        } else {
            Err(bad("not a task record".to_owned()))
        }
    };
    newlines(&text(&store)?)
        .lines()
        .enumerate()
        .map(parse)
        .collect::<Result<_, _>>()
        .map(Some)
}

/// A retired task list rebuilt from its frozen slices in the store, else the file itself.
fn list_text(root: &Path, records: Option<&[Value]>, name: &str) -> Result<Option<String>, String> {
    let source = format!("MiOS:{name}");
    let mut slices = Vec::new();
    for record in records.unwrap_or_default() {
        for slice in record["provenance"]["sources"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let broken = || format!("a provenance slice of {} is malformed", record["id"]);
            if slice["file"].as_str().ok_or_else(broken)? == source {
                let offset = slice["offset"].as_u64().ok_or_else(broken)?;
                slices.push((offset, slice["text"].as_str().ok_or_else(broken)?));
            }
        }
    }
    if !slices.is_empty() {
        slices.sort_unstable();
        return Ok(Some(slices.into_iter().map(|(_, text)| text).collect()));
    }
    let path = root.join(name);
    if !path.is_file() {
        return Ok(None);
    }
    text_lossy(&path)
        .map(|t| Some(newlines(&t)))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Every task number the store holds.
fn task_numbers(records: &[Value]) -> HashSet<String> {
    let numbers = records.iter().map(|r| &r["number"]);
    numbers
        .filter(|n| n.is_i64() || n.is_u64())
        .map(Value::to_string)
        .collect()
}

/// `text` cut before every match of `head`, without what precedes the first.
fn blocks<'a>(text: &'a str, head: &Regex) -> Vec<&'a str> {
    let mut end = text.len();
    let starts: Vec<_> = head.find_iter(text).map(|m| m.start()).collect();
    let mut out: Vec<_> = starts
        .into_iter()
        .rev()
        .map(|start| &text[start..std::mem::replace(&mut end, start)])
        .collect();
    out.reverse();
    out
}

/// The (number, block) of every AGY task: `## task_12 -- title` up to the next such heading.
fn agy_blocks(text: &str) -> Result<Vec<(&str, &str)>, String> {
    let head = re(&format!(r"(?m)^#{{2,3}} {TASK}\s"))?;
    let numbers = head.captures_iter(text).map(|c| c.extract::<1>().1[0]);
    Ok(numbers.zip(blocks(text, &head)).collect())
}

/// The comparable head of a free-prose status: what precedes a ` -- ` continuation or ` (` qualifier.
fn head_token(status: &str, qualifier: &Regex) -> String {
    let head = qualifier.splitn(status, 2).next().unwrap_or_default();
    head.trim()
        .trim_end_matches(['.', ',', ';', ':'])
        .to_lowercase()
}

/// TASKS.md's summary table agrees with each section, and every task it names exists.
fn status_parity(root: &Path) -> Result<Check, String> {
    let records = records(root)?;
    let Some(text) = list_text(root, records.as_deref(), TASKS)? else {
        return Err(format!(
            "{TASKS} not found under {}, on disk or in tasks.jsonl",
            root.display()
        ));
    };

    let section = re(&format!(r"^## ({TASK})\s*(?:--|:)"))?;
    let status = re(r"(?m)^\*\*Status:\*\*\s*(.+?)\s*(?:\||$)")?;
    let mut detail = BTreeMap::new();
    for block in blocks(&text, &re("(?m)^## ")?) {
        if let (Some(id), Some(status)) = (section.captures(block), status.captures(block)) {
            detail.insert(id[1].to_owned(), status[1].trim().to_owned());
        }
    }
    let row = re(&format!(r"^\|\s*({TASK})\s*\|\s*P\d\s*\|\s*([^|]+?)\s*\|"))?;
    let mut rows = BTreeMap::new();
    for line in lines(&text) {
        if let Some(m) = row.captures(&line) {
            rows.insert(m[1].to_owned(), m[3].trim().to_owned());
        }
    }
    if rows.is_empty() {
        let none = format!("{TASKS} summary table has no parseable rows");
        return Ok(Check::of(vec![none], ""));
    }

    let known_status = |s: &str| CLOSED.contains(&s) || UNFINISHED.contains(&s);
    let qualifier = re(r"\s+--\s+|\s*\(")?;
    let mut problems = Vec::new();
    for (id, cell) in &rows {
        let Some(status) = detail.get(id) else {
            if cell == "?" {
                problems.push(format!(
                    "{id}: status is '?' and the task has no section to resolve it"
                ));
            } else if !known_status(cell) {
                problems.push(format!(
                    "{id}: unknown status '{cell}' in the summary table"
                ));
            }
            continue;
        };
        let want = head_token(status, &qualifier);
        if cell == "?" {
            problems.push(format!(
                "{id}: summary table says '?' while the task section says '{want}'"
            ));
        } else if *cell != want {
            problems.push(format!(
                "{id}: summary table says '{cell}', the task section says '{want}'"
            ));
        }
        if !known_status(&want) {
            problems.push(format!("{id}: unknown status '{want}' in the task section"));
        }
    }
    for id in detail.keys().filter(|id| !rows.contains_key(*id)) {
        problems.push(format!(
            "{id}: has a task section but no row in the summary table"
        ));
    }

    // Without a store (a fixture root) a task exists as a section, a row or an AGY heading.
    let known = match &records {
        Some(records) => task_numbers(records),
        None => {
            let agy = list_text(root, None, AGY_TASKS)?.unwrap_or_default();
            let ids = rows.keys().chain(detail.keys());
            ids.map(|id| id.trim_start_matches("task_"))
                .chain(agy_blocks(&agy)?.into_iter().map(|(number, _)| number))
                .map(str::to_owned)
                .collect()
        }
    };
    let named = re(&format!(r"(?-u:\b){TASK}"))?;
    let refs: Vec<_> = named
        .captures_iter(&text)
        .map(|c| by_value(c.extract::<1>().1[0]))
        .collect();
    for (_, number) in refs.iter().collect::<BTreeSet<_>>() {
        if !known.contains(*number) {
            problems.push(format!(
                "VIOLATION: TASKS.md references task_{number}, which names no task"
            ));
        }
    }

    let open = rows
        .values()
        .filter(|s| !CLOSED.contains(&s.as_str()))
        .count();
    Ok(Check::of(
        problems,
        format!(
            "TASKS.md summary table matches every task section and every task it names exists (tasks={} sections={} open={open} references={})",
            rows.len(),
            detail.len(),
            refs.len()
        ),
    ))
}

/// The number of a typed task id from mios.toml [tasks].
fn typed_number<'a>(value: &'a toml::Value, key: &str) -> Result<&'a str, String> {
    let number = value.as_str().and_then(|s| s.strip_prefix("task_"));
    number
        .filter(|n| !n.is_empty() && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            format!(
                "[tasks].{key} = {} is not a typed task id (task_<number>)",
                repr(value)
            )
        })
}

/// Every AGY task from the schema floor on carries the full schema and names only real tasks.
fn schema(root: &Path) -> Result<Check, String> {
    let records = records(root)?;
    let Some(text) = list_text(root, records.as_deref(), AGY_TASKS)? else {
        return Err(format!(
            "{AGY_TASKS} unreadable: not on disk and not in tasks.jsonl"
        ));
    };
    let ssot = if root.join(SSOT).exists() {
        ssot(root)?
    } else {
        toml::Value::Table(toml::Table::new())
    };
    let Some(from) = at(&ssot, "tasks.schema_from") else {
        let none = "mios.toml has no [tasks].schema_from -- without it the schema floor is a constant nobody can lower on purpose";
        return Ok(Check::of(vec![none.to_owned()], ""));
    };
    // Tasks created after the floor that the list files before it, so numbered below it.
    let also = match at(&ssot, "tasks.schema_also") {
        None => &[],
        Some(toml::Value::Array(ids)) => ids.as_slice(),
        Some(other) => {
            return Err(format!(
                "mios.toml [tasks].schema_also = {} is not a list",
                repr(other)
            ))
        }
    };
    let floor = typed_number(from, "schema_from").and_then(|from| {
        let also = also.iter().map(|id| typed_number(id, "schema_also"));
        Ok((from, also.collect::<Result<HashSet<_>, _>>()?))
    });
    let (from, also) = match floor {
        Ok(floor) => floor,
        Err(bad) => return Ok(Check::of(vec![bad], "")),
    };
    let covered = |number: &str| by_value(number) >= by_value(from) || also.contains(number);

    let tasks = agy_blocks(&text)?;
    let demanded: Vec<_> = tasks
        .iter()
        .filter(|(number, block)| {
            let title = block.split('\n').next().unwrap_or_default();
            covered(number) && !title.contains("[DONE]")
        })
        .collect();
    let mut violations = Vec::new();
    for (number, block) in &demanded {
        for field in REQUIRED {
            if !block.contains(&format!("**{field}:**")) {
                violations.push(format!("task_{number}: missing **{field}:**"));
            }
        }
    }

    let known = match &records {
        Some(records) => task_numbers(records),
        None => tasks.iter().map(|(n, _)| (*n).to_owned()).collect(),
    };
    let dep = re(r"(?m)^\*\*Dep:\*\*\s*(.+)$")?;
    let task = re(TASK)?;
    for (number, block) in &demanded {
        let Some(dep) = dep.captures(block) else {
            continue;
        };
        for reference in task.captures_iter(&dep[1]) {
            if !known.contains(&reference[1]) {
                violations.push(format!(
                    "task_{number}: **Dep:** names task_{}, which does not exist",
                    &reference[1]
                ));
            }
        }
    }

    let mut seen = HashSet::new();
    let repeated = tasks.iter().filter(|(n, _)| !seen.insert(*n));
    let duplicates: BTreeSet<_> = repeated.map(|(n, _)| by_value(n)).collect();
    let ceiling = match at(&ssot, "tasks.max_duplicate_ids") {
        Some(ceiling) => ceiling.as_integer().ok_or_else(|| {
            format!(
                "mios.toml [tasks].max_duplicate_ids = {} is not an integer",
                repr(ceiling)
            )
        })?,
        None => {
            violations.push("mios.toml has no [tasks].max_duplicate_ids -- absent is a broken ceiling, not an open one".to_owned());
            return Ok(Check::of(violations, ""));
        }
    };
    if duplicates.len() as i64 > ceiling {
        let first = duplicates.iter().take(8);
        let first: Vec<_> = first.map(|(_, n)| format!("task_{n}")).collect();
        violations.push(format!(
            "duplicate task ids {} > ceiling {ceiling}: {}",
            duplicates.len(),
            repr_list(&first)
        ));
    }
    let count = tasks.iter().filter(|(n, _)| covered(n)).count();
    Ok(Check::of(
        violations,
        format!(
            "{count} task(s) carry the full schema; {}/{ceiling} duplicate ids",
            duplicates.len()
        ),
    ))
}

/// AGY-TASKS.md headings are unique and every Dep names a task that exists.
fn agy(root: &Path) -> Result<Check, String> {
    let records = records(root)?;
    let Some(text) = list_text(root, records.as_deref(), AGY_TASKS)? else {
        return Err(format!(
            "VIOLATION: {AGY_TASKS} not found under {}, on disk or in tasks.jsonl",
            root.display()
        ));
    };
    let lines = lines(&text);

    let heading = re(&format!(r"^#+\s*{TASK}(?:\s+.*)?$"))?;
    let mut headings: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(m) = heading.captures(line) {
            headings.entry(m[1].to_owned()).or_default().push(i + 1);
        }
    }
    let mut repeated: Vec<_> = headings.iter().filter(|(_, at)| at.len() > 1).collect();
    repeated.sort_unstable_by_key(|(_, at)| at[0]);
    let mut problems = Vec::new();
    for (number, at) in repeated {
        let at: Vec<_> = at.iter().map(|n| format!("line {n}")).collect();
        problems.push(format!(
            "VIOLATION: task_{number} is defined multiple times ({})",
            at.join(", ")
        ));
    }

    let known = match &records {
        Some(records) => task_numbers(records),
        None => headings.keys().cloned().collect(),
    };
    let dep = re(r"(?i)\*\*Dep:\*\*(.*)")?;
    let task = re(TASK)?;
    let mut refs = 0;
    for (i, line) in lines.iter().enumerate() {
        let Some(dep) = dep.captures(line) else {
            continue;
        };
        for reference in task.captures_iter(&dep[1]) {
            refs += 1;
            if !known.contains(&reference[1]) {
                problems.push(format!(
                    "VIOLATION: line {} has dangling dependency reference task_{}",
                    i + 1,
                    &reference[1]
                ));
            }
        }
    }
    Ok(Check::of(
        problems,
        format!(
            "AGY task id parity check passed (headings={}, dep_references={refs})",
            headings.len()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (path, body) in files {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        tmp
    }

    #[test]
    fn status_parity_names_each_disagreement() {
        let clean = "| task_1 | P1 | done |\n| task_2 | P2 | planned |\n\n## task_1 -- A\n**Status:** Done -- see task_2 | x\n## task_2 : B\n**Status:** planned (later)\n";
        let check = status_parity(tree(&[(TASKS, clean)]).path()).unwrap();
        assert_eq!(check.findings, [""; 0]);
        assert!(check
            .summary
            .ends_with("(tasks=2 sections=2 open=1 references=5)"));

        let broken = "| task_1 | P1 | ? |\n| task_2 | P2 | done |\n| task_3 | P1 | odd |\n| task_4 | P1 | ? |\n## task_1 -- A\n**Status:** done\n## task_2 -- B\n**Status:** finished; see task_40, task_9\n## task_5 -- C\n**Status:** done\n";
        let check = status_parity(tree(&[(TASKS, broken)]).path()).unwrap();
        assert_eq!(
            check.findings,
            [
                "task_1: summary table says '?' while the task section says 'done'",
                "task_2: summary table says 'done', the task section says 'finished; see task_40, task_9'",
                "task_2: unknown status 'finished; see task_40, task_9' in the task section",
                "task_3: unknown status 'odd' in the summary table",
                "task_4: status is '?' and the task has no section to resolve it",
                "task_5: has a task section but no row in the summary table",
                "VIOLATION: TASKS.md references task_9, which names no task",
                "VIOLATION: TASKS.md references task_40, which names no task",
            ]
        );
    }

    const SCHEMA: &str = "[tasks]\nschema_from = \"task_10\"\nschema_also = [\"task_3\"]\nmax_duplicate_ids = 0\n[tasks.store]\npath = \"tasks.jsonl\"\n";

    #[test]
    fn schema_demands_every_field_from_the_floor_on() {
        let full: String = REQUIRED.map(|f| format!("**{f}:** task_2\n")).concat();
        let clean = format!("## task_2 -- old\n### task_3 -- a\n{full}## task_12 -- b [DONE]\n");
        let check = schema(tree(&[(SSOT, SCHEMA), (AGY_TASKS, &clean)]).path()).unwrap();
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(
            check.summary,
            "2 task(s) carry the full schema; 0/0 duplicate ids"
        );

        let broken = format!(
            "{clean}## task_12 -- c\n{}",
            full.replace("**Verify:**", "")
                .replace("**Dep:** ", "**Dep:** task_77, ")
        );
        let check = schema(tree(&[(SSOT, SCHEMA), (AGY_TASKS, &broken)]).path()).unwrap();
        assert_eq!(
            check.findings,
            [
                "task_12: missing **Verify:**",
                "task_12: **Dep:** names task_77, which does not exist",
                "duplicate task ids 1 > ceiling 0: ['task_12']",
            ]
        );
    }

    #[test]
    fn agy_reads_the_frozen_slices_in_order() {
        let store = |second: &str| {
            let record = |number, offset, text: &str| {
                serde_json::json!({"number": number, "provenance": {"sources": [
                    {"file": "MiOS:AGY-TASKS.md", "offset": offset, "text": text}
                ]}})
            };
            let (first, second) = (record(1, 0, "## task_1 -- A\n"), record(2, 15, second));
            tree(&[
                (SSOT, SCHEMA),
                ("tasks.jsonl", &format!("{second}\n{first}\n")),
            ])
        };
        let check = agy(store("## task_2 -- B\n**Dep:** task_1\n").path()).unwrap();
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(
            check.summary,
            "AGY task id parity check passed (headings=2, dep_references=1)"
        );
        let check = agy(store("## task_1 -- B\n**Dep:** task_1..task_9\n").path()).unwrap();
        assert_eq!(
            check.findings,
            [
                "VIOLATION: task_1 is defined multiple times (line 1, line 2)",
                "VIOLATION: line 3 has dangling dependency reference task_9",
            ]
        );
    }

    #[test]
    fn a_schema_also_that_is_not_a_list_cannot_run() {
        let ssot = SCHEMA.replace("[\"task_3\"]", "\"task_3\"");
        assert!(schema(tree(&[(SSOT, &ssot), (AGY_TASKS, "")]).path()).is_err());
    }

    #[test]
    fn an_unreadable_list_or_store_is_not_clean() {
        let empty = tree(&[]);
        let torn = tree(&[
            (SSOT, SCHEMA),
            ("tasks.jsonl", "{\n"),
            (AGY_TASKS, "## task_1 -- A\n"),
        ]);
        let list = "| task_1 | P1 | done |\n## task_1 -- A\n**Status:** done\n";
        let flat = tree(&[(SSOT, "tasks = 1\n"), (TASKS, list), (AGY_TASKS, list)]);
        for run in [status_parity, schema, agy] {
            assert!(run(empty.path()).is_err());
            assert!(run(torn.path()).is_err());
            assert!(run(flat.path()).is_err());
        }
    }
}
