// AI-hint: Asserts every [laws].enforced_by pointer resolves to live enforcement -- a function definition in the drift script, or a marker in executable text in the postcheck, never a comment.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, automation/99-postcheck.sh

use crate::Report;
use std::path::Path;

const CHECK: &str = "law-enforcers";
const SSOT: &str = "usr/share/mios/mios.toml";
const DRIFT: &str = "automation/98-drift-checks.sh";
const POST: &str = "automation/99-postcheck.sh";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// The part of `99-postcheck.sh` that can actually run: everything before the
/// first top-level `exit 0`, with whole-comment lines dropped.
///
/// Both halves matter: a comment, or a line after `exit 0`, that names an
/// enforcer would otherwise count as the enforcer.
fn executable_text(src: &str) -> String {
    let mut out = String::new();
    for line in src.lines() {
        if line == "exit 0" {
            break;
        }
        if line.trim_start().starts_with('#') {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A shell function definition, the same predicate the drift script's own
/// targets have always been held to.
fn defines(src: &str, name: &str) -> bool {
    src.lines().any(|l| {
        let l = l.trim_end();
        l.strip_prefix(name)
            .map(|rest| rest.trim_start().starts_with("()"))
            .unwrap_or(false)
    })
}

pub fn check(root: &Path) -> Report {
    let Ok(ssot_text) = std::fs::read_to_string(root.join(SSOT)) else {
        return cannot_run(format!("{SSOT} could not be read"));
    };
    let Ok(ssot_val) = ssot_text.parse::<toml::Value>() else {
        return cannot_run(format!("{SSOT} did not parse"));
    };
    let Ok(drift_text) = std::fs::read_to_string(root.join(DRIFT)) else {
        return cannot_run(format!("{DRIFT} could not be read"));
    };
    // Absent is cannot-run, never a pass: every marker target would be unverifiable.
    let Ok(post_raw) = std::fs::read_to_string(root.join(POST)) else {
        return cannot_run(format!("{POST} could not be read"));
    };
    let post_live = executable_text(&post_raw);

    let laws = match ssot_val
        .get("laws")
        .and_then(|l| l.get("laws"))
        .and_then(|l| l.as_array())
    {
        Some(a) if !a.is_empty() => a,
        _ => return cannot_run("mios.toml declares no [laws].laws, so nothing was checked"),
    };

    let mut findings = Vec::new();
    let (mut n_fn, mut n_marker, mut n_process) = (0usize, 0usize, 0usize);

    for law in laws {
        let id = law.get("id").and_then(|v| v.as_integer()).unwrap_or(-1);
        let slug = law.get("slug").and_then(|v| v.as_str()).unwrap_or("?");
        let enforced = law
            .get("enforced_by")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if enforced.split(',').all(|t| t.trim().is_empty()) {
            findings.push(format!("Law {id} ({slug}) declares no enforced_by"));
            continue;
        }

        // A comma list carries the file once: "98-drift-checks.sh:a,b" means
        // both a and b live in that file.
        let mut current_file: Option<String> = None;
        for target in enforced.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let (file, refname) = match target.split_once(':') {
                Some((f, r)) => {
                    current_file = Some(f.trim().to_string());
                    (f.trim().to_string(), r.trim().to_string())
                }
                None => match &current_file {
                    Some(f) => (f.clone(), target.to_string()),
                    None => {
                        findings.push(format!(
                            "Law {id} ({slug}) -> '{target}' names no file and follows no target that did"
                        ));
                        continue;
                    }
                },
            };
            if refname.is_empty() {
                findings.push(format!("Law {id} ({slug}) -> '{target}' names no enforcer"));
                continue;
            }

            match file.as_str() {
                "98-drift-checks.sh" => {
                    n_fn += 1;
                    if !defines(&drift_text, &refname) {
                        findings.push(format!(
                            "Law {id} ({slug}) -> {file}:{refname} is not defined in {DRIFT}"
                        ));
                    }
                }
                "99-postcheck.sh" => {
                    n_marker += 1;
                    if !post_live.contains(&refname) {
                        let alibi = if post_raw.contains(&refname) {
                            " -- it appears only in a comment or after the file's `exit 0`"
                        } else {
                            ""
                        };
                        findings.push(format!(
                            "Law {id} ({slug}) -> {file}:{refname} does not appear in executable \
                             text in {POST}{alibi}"
                        ));
                    }
                }
                // A law enforced by process rather than code is a real category,
                // but it must be DECLARED as one, never fall through in silence.
                "process" => n_process += 1,
                other => findings.push(format!(
                    "Law {id} ({slug}) -> enforcer kind '{other}' is not one this check can \
                     verify; use 98-drift-checks.sh, 99-postcheck.sh, or process"
                )),
            }
        }
    }

    let ok = findings.is_empty();
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary: format!(
            "{} law(s): {n_fn} drift-check function(s), {n_marker} postcheck marker(s) in \
             executable text, {n_process} declared process-enforced",
            laws.len()
        ),
        findings,
    }
}
