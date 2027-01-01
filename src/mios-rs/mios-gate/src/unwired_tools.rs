// AI-hint: Asserts every security tool in [security.unwired].dirs is started by something, or is on the [security.unwired].files list of tools nothing starts, and that no task counts one of those as completed.
// AI-related: usr/share/mios/mios.toml, tasks.jsonl, automation/98-drift-checks.sh

use crate::Report;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

const CHECK: &str = "unwired-tools";
const SSOT: &str = "usr/share/mios/mios.toml";
const TASKS: &str = "tasks.jsonl";
/// Where a mention is no call: prose, tests, and files generated from the tree.
const NOT_A_CALLER: [&str; 13] = [
    "docs/",
    "tests/",
    "field/",
    "usr/share/doc/",
    "usr/share/mios/reference/",
    "usr/share/mios/ai/v1/",
    "usr/share/mios/configurator/",
    "automation/manifest.json",
    "automation/lib/globals.",
    "tools/manifest.json",
    "tools/drift-checks.py",
    "src/mios-rs/mios-gate/",
    "src/mios-rs/mios-tests/",
];
const CODE: [&str; 13] = [
    "py",
    "sh",
    "rs",
    "ps1",
    "js",
    "yml",
    "yaml",
    "service",
    "timer",
    "container",
    "conf",
    "rules",
    "json",
];

fn tracked(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .arg("ls-files")
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("git ls-files failed, so no file was scanned".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// The lines of a file that can start a program. In mios.toml only a command
/// key can: everything else there is a list of names or prose.
fn calling_lines<'a>(path: &'a str, text: &'a str) -> impl Iterator<Item = &'a str> {
    let ssot = path == SSOT;
    text.lines().map(str::trim_start).filter(move |line| {
        !line.starts_with('#')
            && !line.starts_with("//")
            && (!ssot || line.starts_with("Exec") || line.starts_with("cmd"))
    })
}

fn names(line: &str, tool: &str) -> bool {
    let word =
        |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    line.match_indices(tool).any(|(i, _)| {
        !word(line[..i].chars().next_back()) && !word(line[i + tool.len()..].chars().next())
    })
}

/// Whether the line runs the tool by its file name, or imports it.
fn calls(line: &str, tool: &str, stem: &str) -> bool {
    let file = Path::new(tool)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or(tool);
    names(line, file) || (line.contains("import") && names(line, stem))
}

/// The modules of `dirs` that no other file calls. A file without an extension
/// is a command a person runs, so it needs no caller.
fn unwired(files: &[(String, String)], dirs: &[String]) -> BTreeSet<String> {
    let tools: BTreeMap<&str, &str> = files
        .iter()
        .filter(|(p, _)| Path::new(p).extension().is_some())
        .filter(|(p, _)| {
            dirs.iter()
                .any(|d| Path::new(p).parent() == Some(Path::new(d)))
        })
        .filter_map(|(p, _)| Some((p.as_str(), Path::new(p).file_stem()?.to_str()?)))
        .filter(|(_, stem)| *stem != "__init__")
        .collect();
    let mut found: BTreeSet<&str> = BTreeSet::new();
    for (path, text) in files {
        for (tool, stem) in &tools {
            if tool != path
                && !found.contains(tool)
                && text.contains(stem)
                && calling_lines(path, text).any(|l| calls(l, tool, stem))
            {
                found.insert(tool);
            }
        }
    }
    tools
        .keys()
        .filter(|t| !found.contains(*t))
        .map(|t| t.to_string())
        .collect()
}

/// Completed tasks whose work is a tool nothing starts. One that a later task
/// took over (`converted_to`) is answered for by that one.
fn falsely_done(tasks: &str, dead: &BTreeSet<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (i, line) in tasks
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let t: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("{TASKS}:{}: {e}", i + 1))?;
        let taken_over = t["related"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["type"] == "converted_to");
        let place = t["details"]["where"].as_str().unwrap_or_default();
        // Its own first file: a repo-wide clean-up that also touched the tool is another matter.
        let first = place.split([',', ' ']).next().unwrap_or_default();
        if t["status"] == "completed" && !taken_over && dead.contains(first) {
            out.push(format!(
                "task {} is completed, but nothing starts {first}",
                t["number"]
            ));
        }
    }
    Ok(out)
}

fn inspect(root: &Path) -> Result<Report, String> {
    let read = |p: &str| std::fs::read_to_string(root.join(p)).map_err(|e| format!("{p}: {e}"));
    let doc: toml::Value = read(SSOT)?.parse().map_err(|e| format!("{SSOT}: {e}"))?;
    let table = doc
        .get("security")
        .and_then(|s| s.get("unwired"))
        .ok_or("mios.toml has no [security.unwired]")?;
    let list = |key: &str| -> Result<Vec<String>, String> {
        let items = table.get(key).and_then(toml::Value::as_array);
        items
            .ok_or_else(|| format!("[security.unwired].{key} is not a list"))?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("[security.unwired].{key} holds a non-string"))
            })
            .collect()
    };
    let dirs = list("dirs")?;
    let listed: BTreeSet<String> = list("files")?.into_iter().collect();
    let files: Vec<(String, String)> = tracked(root)?
        .into_iter()
        .filter(|p| !NOT_A_CALLER.iter().any(|d| p.starts_with(d)) && !p.contains("/test_"))
        .filter(|p| {
            let ext = Path::new(p).extension().and_then(|e| e.to_str());
            p == SSOT || ext.is_none_or(|e| CODE.contains(&e)) || p.starts_with("usr/libexec/mios/")
        })
        .filter_map(|p| std::fs::read_to_string(root.join(&p)).ok().map(|t| (p, t)))
        .collect();
    let dead = unwired(&files, &dirs);
    if !files
        .iter()
        .any(|(p, _)| dirs.iter().any(|d| p.starts_with(d.as_str())))
    {
        return Err(format!("no tool was found in {}", dirs.join(", ")));
    }
    let mut findings: Vec<String> = dead
        .difference(&listed)
        .map(|f| format!("{f}: nothing starts it, and [security.unwired].files does not say so"))
        .collect();
    findings.extend(
        listed.difference(&dead).map(|f| format!("[security.unwired].files lists {f}, which is started by something or gone: remove the line")),
    );
    findings.extend(falsely_done(&read(TASKS)?, &dead)?);
    Ok(Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{} security tools are started by nothing; all are listed and none is a completed task",
            dead.len()
        ),
        findings,
    })
}

pub fn check(root: &Path) -> Report {
    inspect(root).unwrap_or_else(|why| Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why),
        summary: String::new(),
        findings: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    fn dead(files: &[(&str, &str)]) -> Vec<String> {
        let files: Vec<_> = files
            .iter()
            .map(|(p, t)| (p.to_string(), t.to_string()))
            .collect();
        unwired(&files, &["usr/libexec/mios/sec".to_string()])
            .into_iter()
            .collect()
    }

    #[test]
    fn a_list_a_comment_or_the_tool_itself_starts_nothing() {
        let tool = ("usr/libexec/mios/sec/wipe.py", "wipe.main()");
        let list = (SSOT, "files = [\n  \"usr/libexec/mios/sec/wipe.py\",\n]");
        let note = (
            "automation/9.sh",
            "# wipe.py runs here\necho wipe.pyc wipe swipe",
        );
        assert_eq!(dead(&[tool, list, note]), [tool.0]);
        for caller in [
            (SSOT, "ExecStart = \"/usr/libexec/mios/sec/wipe.py\""),
            ("automation/9.sh", "python3 /usr/libexec/mios/sec/wipe.py"),
            ("usr/lib/mios/a.py", "from sec import wipe"),
        ] {
            assert!(dead(&[tool, caller]).is_empty(), "{caller:?}");
        }
    }

    #[test]
    fn only_a_completed_task_of_the_tool_itself_is_false() {
        let dead: BTreeSet<String> = ["sec/wipe.py".to_string()].into();
        let task = |status: &str, place: &str, related: &str| {
            format!(
                r#"{{"number":7,"status":"{status}","related":[{related}],"details":{{"where":"{place}"}}}}"#
            )
        };
        let found = |line: String| falsely_done(&line, &dead).expect("json").len();
        assert_eq!(found(task("completed", "sec/wipe.py, tests/x.py", "")), 1);
        assert_eq!(found(task("pending", "sec/wipe.py", "")), 0);
        assert_eq!(found(task("completed", "sec/live.py, sec/wipe.py", "")), 0);
        assert_eq!(
            found(task(
                "completed",
                "sec/wipe.py",
                r#"{"id":"b","type":"converted_to"}"#
            )),
            0
        );
        assert!(falsely_done("{", &dead).is_err());
    }
}
