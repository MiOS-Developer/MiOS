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
pub(super) fn lines(text: &str) -> Vec<String> {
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
    if tasks.is_empty() {
        violations.push(format!("{AGY_TASKS} has no parseable task heading"));
    }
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
    if headings.is_empty() {
        problems.push(format!("{AGY_TASKS} has no parseable task heading"));
    }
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
    use super::super::support::fixture::{verify, Do, Do::*, Row};
    use super::*;

    #[test]
    fn task_lists_that_disagree_or_cannot_be_read_are_named() {
        const POLICY: &str = "[tasks]\nschema_from = \"task_10\"\nschema_also = [\"task_3\"]\nmax_duplicate_ids = 0\n[tasks.store]\npath = \"tasks.jsonl\"\n";
        const STORE: &str = "tasks.jsonl";
        const PARITY: &str = "status-parity";
        const LIST: Do = Write(AGY_TASKS, "## task_10 -- a [DONE]\n");
        let full: String = REQUIRED.map(|f| format!("**{f}:** task_2\n")).concat();
        let complete = format!("## task_2 -- old\n### task_3 -- a\n{full}## task_12 -- b [DONE]\n");
        let broken = full
            .replace("**Verify:**", "")
            .replace("**Do NOT:**", "")
            .replace("**Dep:** ", "**Dep:** task_77, ");
        let broken = format!("{complete}## task_12 -- c\n{broken}");
        let twice: String = (20..30)
            .map(|n| format!("## task_{n} -- a [DONE]\n## task_{n} -- b [DONE]\n"))
            .collect();
        let record = |number, file: &str, offset, text: &str| {
            let source = serde_json::json!({"file": file, "offset": offset, "text": text});
            serde_json::json!({"number": number, "provenance": {"sources": [source]}}).to_string()
        };
        let agy_store = |second: &str| {
            let second = record(2, "MiOS:AGY-TASKS.md", 15, second);
            let first = record(1, "MiOS:AGY-TASKS.md", 0, "## task_1 -- A\n");
            format!("{second}\n{first}\n")
        };
        let (ordered, dangling, incomplete) = (
            agy_store("## task_2 -- B\n**Dep:** task_1\n"),
            agy_store("## task_1 -- B\n**Dep:** task_1..task_9\n"),
            agy_store(&format!("## task_12 -- c\n{full}").replace("**Verify:**", "")),
        );
        let row = "| task_1 | P1 | done |\n## task_1 -- A\n**Status:** done -- see task_2\n";
        let frozen_list = record(1, "MiOS:TASKS.md", 0, row);
        let (frozen, frozen_dangling) = (
            format!("{frozen_list}\n{{\"number\": 2}}\n"),
            format!("{frozen_list}\n"),
        );
        let policy = |from: &str, to: &str| {
            assert!(POLICY.contains(from));
            POLICY.replace(from, to)
        };
        let no_floor = policy("schema_from = \"task_10\"\n", "");
        let odd_floor = policy("\"task_10\"", "10");
        let zero_floor = policy("\"task_10\"", "\"task_010\"");
        let odd_also = policy("[\"task_3\"]", "[\"T-3\"]");
        let flat_also = policy("[\"task_3\"]", "\"task_3\"");
        let no_ceiling = policy("max_duplicate_ids = 0\n", "");
        let odd_ceiling = policy("max_duplicate_ids = 0", "max_duplicate_ids = \"0\"");
        let rows: &[Row] = &[
            (
                "both heading styles; prose, qualifier and case after a status are ignored",
                PARITY,
                &[&[Write(TASKS, "| task_1 | P1 | done |\n| task_2 | P2 | planned |\n\n## task_1 -- A\n**Status:** Done -- see task_2 -- or not | x\n## task_2 : B\n**Status:** planned (later)\n")]],
                &[],
                &["clean: TASKS.md summary table matches every task section and every task it names exists (tasks=2 sections=2 open=1 references=5)"],
            ),
            (
                "each disagreement",
                PARITY,
                &[&[Write(TASKS, "| task_1 | P1 | ? |\n| task_2 | P2 | done |\n| task_3 | P1 | odd |\n| task_4 | P1 | ? |\n## task_1 -- A\n**Status:** done\n## task_2 -- B\n**Status:** finished; see task_40, task_9\n## task_5 -- C\n**Status:** done\n")]],
                &[],
                &[
                    "task_1: summary table says '?' while the task section says 'done'",
                    "task_2: summary table says 'done', the task section says 'finished; see task_40, task_9'",
                    "task_2: unknown status 'finished; see task_40, task_9' in the task section",
                    "task_3: unknown status 'odd' in the summary table",
                    "task_4: status is '?' and the task has no section to resolve it",
                    "task_5: has a task section but no row in the summary table",
                    "VIOLATION: TASKS.md references task_9, which names no task",
                    "VIOLATION: TASKS.md references task_40, which names no task",
                ],
            ),
            (
                "an unknown status both sides agree on",
                PARITY,
                &[&[Write(TASKS, "| task_1 | P1 | finished |\n## task_1 -- A\n**Status:** finished\n")]],
                &[],
                &["task_1: unknown status 'finished' in the task section"],
            ),
            (
                "a row with a real status needs no section, and an AGY heading is a task",
                PARITY,
                &[&[
                    Write(TASKS, "| task_1 | P1 | done |\nsee task_9\n"),
                    Write(AGY_TASKS, "## task_9 -- A\n"),
                ]],
                &[],
                &["clean: TASKS.md summary table matches every task section and every task it names exists (tasks=1 sections=0 open=0 references=2)"],
            ),
            (
                "a list without a table",
                PARITY,
                &[&[Write(TASKS, "| ID | Pri | Status |\n")]],
                &[],
                &["TASKS.md summary table has no parseable rows"],
            ),
            (
                "the frozen list wins over the file, and its tasks are the store's",
                PARITY,
                &[&[Write(SSOT, POLICY), Write(STORE, &frozen), Write(TASKS, "stub\n")]],
                &[],
                &["clean: TASKS.md summary table matches every task section and every task it names exists (tasks=1 sections=1 open=0 references=3)"],
            ),
            (
                "a task the frozen list names and the store lacks",
                PARITY,
                &[&[Write(SSOT, POLICY), Write(STORE, &frozen_dangling)]],
                &[],
                &["VIOLATION: TASKS.md references task_2, which names no task"],
            ),
            (
                "no TASKS.md",
                PARITY,
                &[],
                &[],
                &["cannot run: TASKS.md not found under <root>, on disk or in tasks.jsonl"],
            ),
            (
                "every field from the floor on, and [DONE] exempts",
                "schema",
                &[&[Write(SSOT, POLICY), Write(AGY_TASKS, &complete)]],
                &[],
                &["clean: 2 task(s) carry the full schema; 0/0 duplicate ids"],
            ),
            (
                "missing fields, a dangling Dep and a repeated id",
                "schema",
                &[&[Write(SSOT, POLICY), Write(AGY_TASKS, &broken)]],
                &[],
                &[
                    "task_12: missing **Verify:**",
                    "task_12: missing **Do NOT:**",
                    "task_12: **Dep:** names task_77, which does not exist",
                    "duplicate task ids 1 > ceiling 0: ['task_12']",
                ],
            ),
            (
                "the first eight repeated ids are shown",
                "schema",
                &[&[Write(SSOT, POLICY), Write(AGY_TASKS, &twice)]],
                &[],
                &["duplicate task ids 10 > ceiling 0: ['task_20', 'task_21', 'task_22', 'task_23', 'task_24', 'task_25', 'task_26', 'task_27']"],
            ),
            (
                "a missing field in the frozen list",
                "schema",
                &[&[Write(SSOT, POLICY), Write(STORE, &incomplete)]],
                &[],
                &["task_12: missing **Verify:**"],
            ),
            (
                "no schema floor",
                "schema",
                &[&[Write(SSOT, &no_floor), LIST]],
                &[],
                &["mios.toml has no [tasks].schema_from -- without it the schema floor is a constant nobody can lower on purpose"],
            ),
            (
                "no mios.toml",
                "schema",
                &[&[LIST]],
                &[],
                &["mios.toml has no [tasks].schema_from -- without it the schema floor is a constant nobody can lower on purpose"],
            ),
            (
                "a floor that is no task id",
                "schema",
                &[&[Write(SSOT, &odd_floor), LIST]],
                &[],
                &["[tasks].schema_from = 10 is not a typed task id (task_<number>)"],
            ),
            (
                "a floor with a leading zero",
                "schema",
                &[&[Write(SSOT, &zero_floor), LIST]],
                &[],
                &["[tasks].schema_from = 'task_010' is not a typed task id (task_<number>)"],
            ),
            (
                "an extra task that is no task id",
                "schema",
                &[&[Write(SSOT, &odd_also), LIST]],
                &[],
                &["[tasks].schema_also = 'T-3' is not a typed task id (task_<number>)"],
            ),
            (
                "extra tasks that are not a list",
                "schema",
                &[&[Write(SSOT, &flat_also), LIST]],
                &[],
                &["cannot run: mios.toml [tasks].schema_also = 'task_3' is not a list"],
            ),
            (
                "no ceiling on repeated ids",
                "schema",
                &[&[Write(SSOT, &no_ceiling), LIST]],
                &[],
                &["mios.toml has no [tasks].max_duplicate_ids -- absent is a broken ceiling, not an open one"],
            ),
            (
                "a ceiling that is not a number",
                "schema",
                &[&[Write(SSOT, &odd_ceiling), LIST]],
                &[],
                &["cannot run: mios.toml [tasks].max_duplicate_ids = '0' is not an integer"],
            ),
            (
                "a schema list without a task",
                "schema",
                &[&[Write(SSOT, POLICY), Write(AGY_TASKS, "")]],
                &[],
                &["AGY-TASKS.md has no parseable task heading"],
            ),
            (
                "no AGY-TASKS.md for the schema",
                "schema",
                &[],
                &[],
                &["cannot run: AGY-TASKS.md unreadable: not on disk and not in tasks.jsonl"],
            ),
            (
                "the frozen slices are read in order",
                "agy",
                &[&[Write(SSOT, POLICY), Write(STORE, &ordered)]],
                &[],
                &["clean: AGY task id parity check passed (headings=2, dep_references=1)"],
            ),
            (
                "a repeated heading and a dangling span end in the frozen list",
                "agy",
                &[&[Write(SSOT, POLICY), Write(STORE, &dangling)]],
                &[],
                &[
                    "VIOLATION: task_1 is defined multiple times (line 1, line 2)",
                    "VIOLATION: line 3 has dangling dependency reference task_9",
                ],
            ),
            (
                "a file on disk; a Dep of none and a leading zero name nothing",
                "agy",
                &[&[Write(AGY_TASKS, "\n## task_1 -- A\n**Dep:** none\n\n## task_2 -- B\n**dep:** task_1, task_09\n## task_02 -- C\n")]],
                &[],
                &["clean: AGY task id parity check passed (headings=2, dep_references=1)"],
            ),
            (
                "a repeated heading and a dangling Dep in a file on disk",
                "agy",
                &[&[Write(AGY_TASKS, "\n## task_1 -- A\n**Dep:** none\n## task_1 -- B\n## task_3 -- C\n**Dep:** task_99999\n")]],
                &[],
                &[
                    "VIOLATION: task_1 is defined multiple times (line 2, line 4)",
                    "VIOLATION: line 6 has dangling dependency reference task_99999",
                ],
            ),
            (
                "an AGY list without a task",
                "agy",
                &[&[Write(AGY_TASKS, "# Tasks\n")]],
                &[],
                &["AGY-TASKS.md has no parseable task heading"],
            ),
            (
                "no AGY-TASKS.md",
                "agy",
                &[],
                &[],
                &["cannot run: VIOLATION: AGY-TASKS.md not found under <root>, on disk or in tasks.jsonl"],
            ),
        ];
        // A store that cannot be read stops every check, whatever is on disk.
        let list = "| task_1 | P1 | done |\n## task_1 -- A\n**Status:** done\n";
        let unread: &[(&str, &[Do], &[&str])] = &[
            (
                "a torn store",
                &[Write(SSOT, POLICY), Write(STORE, "{\n")],
                &["cannot run: <root>/tasks.jsonl:1: invalid JSON: *"],
            ),
            (
                "a store line that is no record",
                &[Write(SSOT, POLICY), Write(STORE, "{}\n[]\n")],
                &["cannot run: <root>/tasks.jsonl:2: not a task record"],
            ),
            (
                "a malformed slice",
                &[
                    Write(SSOT, POLICY),
                    Write(
                        STORE,
                        "{\"id\": \"a\", \"provenance\": {\"sources\": [{}]}}\n",
                    ),
                ],
                &["cannot run: a provenance slice of \"a\" is malformed"],
            ),
            (
                "[tasks] is not a table",
                &[Write(SSOT, "tasks = 1\n")],
                &["cannot run: mios.toml [tasks] is not a table"],
            ),
            (
                "a store path that is not a string",
                &[Write(SSOT, "[tasks.store]\npath = 1\n")],
                &["cannot run: mios.toml [tasks.store].path is not a string"],
            ),
        ];
        let lists = [Write(TASKS, list), Write(AGY_TASKS, list)];
        let trees: Vec<[&[Do]; 2]> = unread
            .iter()
            .map(|(_, tree, _)| [&lists[..], tree])
            .collect();
        let unread = unread
            .iter()
            .zip(&trees)
            .flat_map(|((name, _, want), tree)| {
                let checks = CHECKS.iter().map(|c| c.0);
                checks.map(move |check| (*name, check, &tree[..], &[][..], *want))
            });
        let unread: Vec<Row> = unread.collect();
        verify(CHECKS, &[rows, &unread].concat());
    }
}
