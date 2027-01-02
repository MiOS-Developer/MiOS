// AI-hint: Per-type structural validators for mios-template-compile; every registered template type is validated here or allowlisted-as-unvalidated in mios.toml [template_validation.unvalidated] with a reason (task 1916).
// AI-doc: usr/share/doc/mios/manual/tools.md
// AI-related: tools/native/mios-template-compile/src/main.rs, usr/share/mios/mios.toml, automation/98-drift-checks.sh

//! Fail-closed validator table. `validate` returns `Ok(())` (valid),
//! `Err(msg)` (broken) or `Err("no validator ...")` for a type that has neither
//! a validator nor an allowlist entry. A missing tool is a failure, not a pass.

use std::collections::BTreeMap;

/// Types that have a validator in this module (the rest live in main.rs).
pub const BUILTIN_TYPES: &[&str] = &[
    "rust",
    "typescript",
    "powershell",
    "systemd-unit",
    "systemd-timer",
    "quadlet",
    "quadlet-container",
    "quadlet-pod",
    "quadlet-network",
    "quadlet-volume",
    "adr",
    "markdown-doc",
    "roadmap",
    "roadmap-ws",
    "kitfile",
    "artifact-prompt",
    "research-prompt",
];

pub fn validate(name: &str, text: &str) -> Result<(), String> {
    match name {
        "rust" => balanced(text, Lang::Rust),
        "typescript" => balanced(text, Lang::Ts),
        "powershell" => balanced(text, Lang::Ps),
        "systemd-unit" => ini(text, &["Unit", "Service", "Install"], &["Service"], &[]),
        "systemd-timer" => ini(text, &["Unit", "Timer", "Install"], &["Timer"], &[("Timer", "OnCalendar")]),
        "quadlet" | "quadlet-container" => ini(
            text,
            &["Unit", "Container", "Install", "Service"],
            &["Container"],
            &[("Container", "Image")],
        ),
        "quadlet-pod" => ini(text, &["Unit", "Pod", "Install", "Service"], &["Pod"], &[]),
        "quadlet-network" => ini(text, &["Unit", "Network", "Install", "Service"], &["Network"], &[]),
        "quadlet-volume" => ini(text, &["Unit", "Volume", "Install", "Service"], &["Volume"], &[]),
        "adr" => adr(text),
        "markdown-doc" | "artifact-prompt" | "research-prompt" => markdown(text),
        "roadmap" => roadmap(text),
        "roadmap-ws" => roadmap_ws(text),
        "kitfile" => serde_yaml::from_str::<serde_yaml::Value>(text)
            .map(|_| ())
            .map_err(|e| format!("YAML Parse Error: {e}")),
        _ => Err(format!(
            "no validator for template type '{name}' and it is not in [template_validation.unvalidated] (fail-closed)"
        )),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Lang {
    Rust,
    Ts,
    Ps,
}

/// Delimiter balance outside comments and string literals, plus non-empty code.
fn balanced(text: &str, lang: Lang) -> Result<(), String> {
    let c: Vec<char> = text.chars().collect();
    let mut stack: Vec<(char, usize)> = Vec::new();
    let (mut i, mut line, mut code) = (0usize, 1usize, 0usize);
    while i < c.len() {
        let ch = c[i];
        let nx = c.get(i + 1).copied().unwrap_or('\0');
        if ch == '\n' {
            line += 1;
        }
        let line_comment = if lang == Lang::Ps {
            ch == '#'
        } else {
            ch == '/' && nx == '/'
        };
        if line_comment {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let block = if lang == Lang::Ps {
            ch == '<' && nx == '#'
        } else {
            ch == '/' && nx == '*'
        };
        if block {
            let end: [char; 2] = if lang == Lang::Ps {
                ['#', '>']
            } else {
                ['*', '/']
            };
            i += 2;
            loop {
                if i + 1 >= c.len() {
                    return Err(format!("unterminated block comment (line {line})"));
                }
                if c[i] == '\n' {
                    line += 1;
                }
                if c[i] == end[0] && c[i + 1] == end[1] {
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        let quote =
            ch == '"' || (ch == '\'' && lang != Lang::Rust) || (ch == '`' && lang == Lang::Ts);
        if quote {
            let start = line;
            i += 1;
            loop {
                if i >= c.len() {
                    return Err(format!("unterminated string literal (line {start})"));
                }
                if c[i] == '\n' {
                    if lang == Lang::Ts && ch != '`' {
                        return Err(format!("unterminated string literal (line {start})"));
                    }
                    line += 1;
                }
                if c[i] == '\\' && lang != Lang::Ps {
                    i += 2;
                    continue;
                }
                if c[i] == '`' && lang == Lang::Ps {
                    i += 2;
                    continue;
                }
                if c[i] == ch {
                    break;
                }
                i += 1;
            }
            i += 1;
            code += 1;
            continue;
        }
        if ch == '\'' && lang == Lang::Rust {
            // char literal 'x' / '\n'; anything else is a lifetime
            if nx == '\\' {
                if let Some(p) = c[i + 2..].iter().take(10).position(|&x| x == '\'') {
                    i += p + 3;
                    continue;
                }
            } else if c.get(i + 2) == Some(&'\'') {
                i += 3;
                continue;
            }
        }
        match ch {
            '(' | '[' | '{' => stack.push((ch, line)),
            ')' | ']' | '}' => {
                let want = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                match stack.pop() {
                    Some((o, _)) if o == want => {}
                    _ => return Err(format!("unbalanced '{ch}' (line {line})")),
                }
            }
            _ if !ch.is_whitespace() => code += 1,
            _ => {}
        }
        i += 1;
    }
    if let Some((o, l)) = stack.pop() {
        return Err(format!("unclosed '{o}' (line {l})"));
    }
    if code == 0 {
        return Err("no code outside comments".into());
    }
    Ok(())
}

/// systemd / Quadlet unit syntax: sections, Key=Value, required sections and keys.
fn ini(
    text: &str,
    allowed: &[&str],
    need_sections: &[&str],
    need_keys: &[(&str, &str)],
) -> Result<(), String> {
    let mut sec: Option<String> = None;
    let mut seen: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut cont = false;
    for (n, raw) in text.lines().enumerate() {
        let l = raw.trim();
        let was_cont = cont;
        cont = raw.trim_end().ends_with('\\');
        if was_cont || l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if let Some(s) = l.strip_prefix('[') {
            let s = s
                .strip_suffix(']')
                .ok_or(format!("line {}: malformed section header '{l}'", n + 1))?;
            if !allowed.contains(&s) {
                return Err(format!("line {}: unknown section [{s}]", n + 1));
            }
            seen.entry(s.to_string()).or_default();
            sec = Some(s.to_string());
        } else {
            let (k, _) = l
                .split_once('=')
                .ok_or(format!("line {}: not Key=Value: '{l}'", n + 1))?;
            let k = k.trim();
            if k.is_empty()
                || !k
                    .chars()
                    .all(|x| x.is_ascii_alphanumeric() || x == '_' || x == '-')
            {
                return Err(format!("line {}: invalid key '{k}'", n + 1));
            }
            match &sec {
                Some(s) => seen.get_mut(s).unwrap().push(k.to_string()),
                None => return Err(format!("line {}: key '{k}' before any section", n + 1)),
            }
        }
    }
    for s in need_sections {
        if !seen.contains_key(*s) {
            return Err(format!("missing required section [{s}]"));
        }
    }
    for (s, k) in need_keys {
        if !seen.get(*s).is_some_and(|v| v.iter().any(|x| x == k)) {
            return Err(format!("missing required key {k}= in [{s}]"));
        }
    }
    Ok(())
}

fn fences_ok(text: &str) -> Result<(), String> {
    let n = text
        .lines()
        .filter(|l| l.trim_start().starts_with("```"))
        .count();
    if n % 2 != 0 {
        return Err("unbalanced ``` code fence".into());
    }
    Ok(())
}

fn markdown(text: &str) -> Result<(), String> {
    if !text.contains("AI-hint:") {
        return Err("missing AI-hint header".into());
    }
    fences_ok(text)
}

fn adr(text: &str) -> Result<(), String> {
    let body: Vec<&str> = text
        .lines()
        .skip_while(|l| l.trim().is_empty() || l.trim_start().starts_with("<!--"))
        .collect();
    if body.first().map(|l| l.trim()) != Some("---") {
        return Err("front matter must open with '---' after the header comments".into());
    }
    let end = body[1..]
        .iter()
        .position(|l| l.trim() == "---")
        .ok_or("front matter is not closed with '---'")?;
    let fm = body[1..=end].join("\n");
    let v: serde_yaml::Value =
        serde_yaml::from_str(&fm).map_err(|e| format!("front matter YAML: {e}"))?;
    for k in ["adr", "title", "status", "date"] {
        if v.get(k).is_none() {
            return Err(format!("front matter missing '{k}'"));
        }
    }
    if !body[end + 2..].iter().any(|l| l.starts_with("# ADR-")) {
        return Err("missing '# ADR-<id>:' title heading".into());
    }
    for h in [
        "## Status",
        "## Context",
        "## Decision",
        "## Rationale",
        "## Consequences",
    ] {
        if !body.iter().any(|l| l.trim() == h) {
            return Err(format!("missing section '{h}'"));
        }
    }
    fences_ok(text)
}

fn roadmap(text: &str) -> Result<(), String> {
    for m in ["ROADMAP_ROLLUP", "ROADMAP_INDEX"] {
        let (s, e) = (
            text.find(&format!("<!-- {m}_START -->")),
            text.find(&format!("<!-- {m}_END -->")),
        );
        match (s, e) {
            (Some(s), Some(e)) if s < e => {}
            _ => {
                return Err(format!(
                    "marker pair {m}_START/{m}_END missing or out of order"
                ))
            }
        }
    }
    if !text.lines().any(|l| l.starts_with("# MiOS Roadmap")) {
        return Err("missing '# MiOS Roadmap' heading".into());
    }
    Ok(())
}

fn roadmap_ws(text: &str) -> Result<(), String> {
    if !text.lines().any(|l| l.starts_with("## WS-")) {
        return Err("missing '## WS-<id>' heading".into());
    }
    let open = text
        .find("<!--\n")
        .ok_or("missing metadata comment block")?;
    // the metadata block is the first bare '<!--' line, after the AI-hint comment
    let rest = &text[open..];
    let close = rest
        .find("-->")
        .ok_or("metadata comment block is not closed")?;
    let meta = &rest[..close];
    for k in ["id:", "title:", "status:", "priority:", "acceptance:"] {
        if !meta.lines().any(|l| l.trim_start().starts_with(k)) {
            return Err(format!("metadata block missing '{k}'"));
        }
    }
    if !text
        .lines()
        .any(|l| l.starts_with("### ") && l.contains("(→ task_"))
    {
        return Err("missing '### <id>-NN — ...  (→ task_N)' task heading".into());
    }
    Ok(())
}
