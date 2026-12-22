// AI-hint: Writes or checks the verb and capability manifests projected from mios.toml, writes and measures AI-hint headers, and searches the app inventory through agent-pipe.
// AI-related: usr/libexec/mios/mios-ai-capabilities-gen, usr/libexec/mios/mios-ai-hint-coverage, usr/libexec/mios/mios-ai-manifest-gen, usr/libexec/mios/mios-ai-tag, usr/libexec/mios/mios-app-search, usr/lib/mios/mios_tools/ai_tag.py
use crate::support::{self, at, float_repr, Json, Outcome};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::Path,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-ai-capabilities-gen", |args| {
        exit("mios-ai-capabilities-gen", capabilities_main(args))
    }),
    ("mios-ai-hint-coverage", |args| {
        exit("mios-ai-hint-coverage", coverage_main(args))
    }),
    ("mios-ai-manifest-gen", |args| {
        exit("mios-ai-manifest-gen", manifest_main(args))
    }),
    ("mios-ai-tag", |args| exit("mios-ai-tag", tag_main(args))),
    ("mios-app-search", |args| {
        exit("mios-app-search", search_main(args))
    }),
];

fn exit(program: &str, done: Outcome<i32>) -> i32 {
    done.unwrap_or_else(|e| {
        eprintln!("{program}: {e}");
        1
    })
}

// ---- argparse ----

#[derive(Debug, Default)]
struct Args {
    given: Vec<(&'static str, String)>,
    words: Vec<String>,
}

impl Args {
    fn has(&self, name: &str) -> bool {
        self.given.iter().any(|row| row.0 == name)
    }
    fn all(&self, name: &str) -> Vec<String> {
        let rows = self.given.iter().filter(|row| row.0 == name);
        rows.map(|row| row.1.clone()).collect()
    }
    fn last(&self, name: &str) -> Option<String> {
        self.all(name).pop()
    }
    fn int(&self, name: &str) -> Result<Option<i64>, String> {
        let Some(text) = self.last(name) else {
            return Ok(None);
        };
        let bad = |_| format!("argument {name}: invalid int value: {}", quoted(&text));
        text.trim().parse().map(Some).map_err(bad)
    }
}

/// argparse's reading of `args`; `options` says which take a value, `words` whether the tool has positionals.
fn parse(args: &[String], options: &[(&'static str, bool)], words: bool) -> Result<Args, String> {
    type Found = (&'static str, bool, Option<String>);
    let find = |arg: &str| -> Result<Option<Found>, String> {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (arg.to_owned(), None),
        };
        let name = if name == "-h" { "--help".into() } else { name };
        let mut near: Vec<_> = options.iter().filter(|o| o.0 == name).collect();
        if near.is_empty() && name.starts_with("--") && name.len() > 2 {
            near = options.iter().filter(|o| o.0.starts_with(&name)).collect();
        }
        match near[..] {
            [] => Ok(None),
            [one] => Ok(Some((one.0, one.1, value))),
            _ => {
                let names: Vec<_> = near.iter().map(|o| o.0).collect();
                Err(format!(
                    "ambiguous option: {arg} could match {}",
                    names.join(", ")
                ))
            }
        }
    };
    let is_word = |arg: &str| -> Result<bool, String> {
        let digits = |rest: &str| rest.starts_with(|c: char| c.is_ascii_digit() || c == '.');
        let number = arg.strip_prefix('-').is_some_and(digits) && arg.parse::<f64>().is_ok();
        Ok(!arg.starts_with('-')
            || arg.len() == 1
            || (find(arg)?.is_none() && (number || arg.contains(' '))))
    };
    let (mut out, mut extra) = (Args::default(), Vec::new());
    let (mut rest, mut only_words, mut run) = (args.iter().peekable(), false, true);
    while let Some(arg) = rest.next() {
        if only_words || is_word(arg)? {
            // argparse gives the positional only its first unbroken run of words.
            if words && (run || out.words.is_empty()) {
                out.words.push(arg.clone());
                run = true;
            } else {
                extra.push(arg.clone());
            }
            continue;
        }
        if arg == "--" {
            only_words = true;
            continue;
        }
        run = false;
        match find(arg)? {
            None => extra.push(arg.clone()),
            Some((name, false, None)) => {
                out.given.push((name, String::new()));
                if name == "--help" {
                    return Ok(out);
                }
            }
            Some((name, false, Some(value))) => {
                let value = quoted(&value);
                return Err(format!(
                    "argument {name}: ignored explicit argument {value}"
                ));
            }
            Some((name, true, Some(value))) => out.given.push((name, value)),
            Some((name, true, None)) => match rest.peek() {
                Some(value) if *value != "--" && is_word(value)? => {
                    out.given.push((name, (*value).clone()));
                    rest.next();
                }
                _ => return Err(format!("argument {name}: expected one argument")),
            },
        }
    }
    if words && out.words.is_empty() {
        return Err("the following arguments are required: query".into());
    }
    if !extra.is_empty() {
        return Err(format!("unrecognized arguments: {}", extra.join(" ")));
    }
    Ok(out)
}

/// Exit 2 with the usage paragraph of `help`, as argparse does.
fn refuse(program: &str, help: &str, message: &str) -> i32 {
    let usage = help.split("\n\n").next().unwrap_or_default();
    eprintln!("{usage}\n{program}: error: {message}");
    2
}

/// `parse`, with `-h`/`--help` and refusals already answered as an exit code.
fn arguments(
    program: &str,
    help: &str,
    args: &[String],
    options: &[(&'static str, bool)],
    words: bool,
) -> Result<Args, i32> {
    let options: Vec<_> = [("--help", false)].iter().chain(options).copied().collect();
    let parsed = parse(args, &options, words).map_err(|e| refuse(program, help, &e))?;
    if parsed.has("--help") {
        support::quiet_pipe();
        println!("{help}");
        return Err(0);
    }
    Ok(parsed)
}

/// Python's repr() of a string, for messages.
fn quoted(text: &str) -> String {
    let mark = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(mark);
    for c in text.chars() {
        match c {
            c if c == mark || c == '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(mark);
    out
}

// ---- projections of mios.toml ----

const CAPABILITIES_DOC: &str =
    "mios-ai-capabilities-gen -- project mios.toml [verbs.*]+[recipes.*] -> the
unified, RBAC-filterable capability manifest ai/v1/capabilities.generated.json.

  mios-ai-capabilities-gen          # regenerate the manifest (write)
  mios-ai-capabilities-gen --check  # verify committed == projection (exit 1 on drift)

The committed artifact is projected at ceiling=interactive (every known-tier
capability); agent-pipe filters it again per caller at request time.
Paths override via MIOS_TOML / MIOS_CAPS_OUT.";

const MANIFEST_DOC: &str =
    "mios-ai-manifest-gen -- project mios.toml [verbs.*] -> ai/v1/tools.generated.json.

Usage:
  mios-ai-manifest-gen           # regenerate the manifest (write)
  mios-ai-manifest-gen --check   # verify the committed manifest is in sync (exit 1 on drift)
  mios-ai-manifest-gen --root DIR  # take every default path from under DIR

The generated manifest is the COMMITTED, diffable projection of the live verb
catalog (registry_kind=\"verb-catalog\") -- distinct from the file-backed Hermes
build-tools registry (ai/v1/tools.json, registry_kind=\"hermes-build-tools\").";

/// Permission tiers a capability may have, least privileged first; the committed projection admits all of them.
const TIERS: [&str; 3] = ["read", "write", "interactive"];

fn env_or(name: &str, default: String) -> String {
    std::env::var(name).unwrap_or(default)
}

fn read_toml(path: &str) -> Outcome<toml::Table> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(text
        .parse()
        .map_err(|e: toml::de::Error| format!("{path}: {}", e.message()))?)
}

/// The sub-tables of [`section`].
fn tables<'a>(
    doc: &'a toml::Table,
    section: &str,
) -> impl Iterator<Item = (&'a String, &'a toml::Table)> {
    let rows = doc.get(section).and_then(toml::Value::as_table);
    rows.into_iter()
        .flatten()
        .filter_map(|(name, spec)| Some((name, spec.as_table()?)))
}

/// A verb the agent may call; an entry without `section` is a configurator button.
fn verbs(doc: &toml::Table) -> impl Iterator<Item = (&String, &toml::Table)> {
    tables(doc, "verbs").filter(|(_, spec)| spec.contains_key("section"))
}

fn truthy(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(text) => !text.is_empty(),
        toml::Value::Integer(n) => *n != 0,
        toml::Value::Float(n) => *n != 0.0,
        toml::Value::Boolean(yes) => *yes,
        toml::Value::Array(rows) => !rows.is_empty(),
        toml::Value::Table(rows) => !rows.is_empty(),
        toml::Value::Datetime(_) => true,
    }
}

/// `str(value)`
fn text(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Boolean(yes) => if *yes { "True" } else { "False" }.into(),
        toml::Value::Float(n) => float_repr(*n),
        other => other.to_string(),
    }
}

/// `int(value)`, None where Python raises.
fn int(value: &toml::Value) -> Option<i64> {
    match value {
        toml::Value::Integer(n) => Some(*n),
        toml::Value::Boolean(yes) => Some(i64::from(*yes)),
        toml::Value::Float(n) if n.is_finite() => Some(*n as i64),
        toml::Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn field(spec: &toml::Table, key: &str, default: &str) -> String {
    spec.get(key).map_or_else(|| default.into(), text)
}

/// `str(value)`
fn json_text(value: &Json) -> String {
    match value {
        Json::Str(text) => text.clone(),
        other => json_repr(other),
    }
}

/// `repr(value)`
fn json_repr(value: &Json) -> String {
    let joined = |rows: Vec<String>| rows.join(", ");
    match value {
        Json::Null => "None".into(),
        Json::Bool(yes) => if *yes { "True" } else { "False" }.into(),
        Json::Str(text) => quoted(text),
        Json::List(rows) => format!("[{}]", joined(rows.iter().map(json_repr).collect())),
        Json::Dict(rows) => {
            let row =
                |(key, value): &(String, Json)| format!("{}: {}", quoted(key), json_repr(value));
            format!("{{{}}}", joined(rows.iter().map(row).collect()))
        }
        number => number.dumps(false, false),
    }
}

fn filled(value: Option<&Json>) -> Option<&Json> {
    value.filter(|v| {
        !matches!(v, Json::Null | Json::Bool(false) | Json::Int(0))
            && !matches!(v, Json::Str(s) if s.is_empty())
            && !matches!(v, Json::List(r) if r.is_empty())
            && !matches!(v, Json::Dict(r) if r.is_empty())
    })
}

fn string(text: impl Into<String>) -> Json {
    Json::Str(text.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn first(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

struct Skill {
    description: String,
    /// The verbs and skills its steps call.
    uses: Vec<String>,
}

fn skills(dir: &Path) -> Outcome<BTreeMap<String, Skill>> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter(|p| {
            !p.file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
        })
        .collect();
    paths.sort();
    let mut out = BTreeMap::new();
    for path in paths {
        let Some(spec @ Json::Dict(_)) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|body| Json::parse(&body).ok())
        else {
            continue;
        };
        let body = filled(spec.get("body")).unwrap_or(&spec);
        let uses = match (body, filled(body.get("steps"))) {
            (Json::Dict(_), None) => Vec::new(),
            (Json::Dict(_), Some(Json::List(steps))) => steps
                .iter()
                .filter_map(|step| filled(step.get("verb")).map(json_text))
                .collect(),
            // Guessing here would rate the skill as safe as one that calls nothing.
            _ => return Err(format!("{}: body.steps is not a list", path.display()).into()),
        };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = filled(spec.get("name")).map_or_else(|| stem.into_owned(), json_text);
        let description = spec.get("description").map(json_text).unwrap_or_default();
        out.insert(name, Skill { description, uses });
    }
    Ok(out)
}

fn rank(tier: &str) -> usize {
    let tier = tier.trim().to_lowercase();
    let known = TIERS.iter().position(|known| *known == tier);
    known.unwrap_or(TIERS.len())
}

/// The highest tier among everything `name` reaches: a cycle takes the strictest tier, an unknown step an unknown one.
fn skill_tier(
    name: &str,
    skills: &BTreeMap<String, Skill>,
    verbs: &BTreeMap<&str, String>,
    seen: &mut Vec<String>,
) -> String {
    if seen.iter().any(|s| s == name) {
        return TIERS[TIERS.len() - 1].into();
    }
    seen.push(name.into());
    let mut best: Option<String> = None;
    for used in skills.get(name).map_or(&[][..], |s| &s.uses) {
        let tier = if let Some(tier) = verbs.get(used.as_str()) {
            tier.clone()
        } else if skills.contains_key(used) {
            skill_tier(used, skills, verbs, seen)
        } else {
            "(unknown)".into()
        };
        if best.as_ref().is_none_or(|b| rank(&tier) > rank(b)) {
            best = Some(tier);
        }
    }
    seen.pop();
    best.unwrap_or_else(|| "read".into())
}

fn capabilities(toml_path: &str) -> Outcome<Json> {
    let doc = read_toml(toml_path)?;
    let beside = Path::new(toml_path).parent().unwrap_or(Path::new(""));
    let skills = skills(&beside.join("skills"))?;
    let row =
        |name: &str, kind: &str, tier: &str, extra: Option<(&str, Vec<String>)>, about: &str| {
            let mut row = vec![
                ("name".into(), string(name)),
                ("kind".into(), string(kind)),
                ("tier".into(), string(tier)),
            ];
            if let Some((key, items)) = extra {
                let items = items.into_iter().map(Json::Str).collect();
                row.push((key.into(), Json::List(items)));
            }
            row.push(("description".into(), string(first(about, 200))));
            Json::Dict(row)
        };
    let known = |tier: &str| rank(tier) < TIERS.len();
    // In (kind, name) order, which is the committed order.
    let mut data = Vec::new();
    for (name, spec) in tables(&doc, "recipes").collect::<BTreeMap<_, _>>() {
        let tier = field(spec, "permission", "read");
        if known(&tier) {
            let on = |platform: &&str| spec.get(*platform).is_some_and(truthy);
            let platforms = ["linux", "windows"].iter().copied().filter(on);
            let platforms = Some(("platforms", platforms.map(str::to_owned).collect()));
            let about = field(spec, "description", "");
            data.push(row(name, "recipe", &tier, platforms, &about));
        }
    }
    let tiers: BTreeMap<_, _> = verbs(&doc)
        .map(|(name, spec)| (name.as_str(), field(spec, "permission", "read")))
        .collect();
    for (name, skill) in &skills {
        let tier = skill_tier(name, &skills, &tiers, &mut Vec::new());
        if known(&tier) {
            let uses = Some(("uses", skill.uses.clone()));
            data.push(row(name, "skill", &tier, uses, &skill.description));
        }
    }
    for (name, spec) in verbs(&doc).collect::<BTreeMap<_, _>>() {
        let tier = &tiers[name.as_str()];
        if known(tier) {
            let about = spec.get("description").filter(|v| truthy(v));
            let about = about.map_or_else(|| field(spec, "desc", ""), text);
            data.push(row(name, "verb", tier, None, &about));
        }
    }
    let count = |key: &str| {
        let mut rows: Vec<(String, Json)> = Vec::new();
        for value in data.iter().filter_map(|c| c.get(key)?.as_str()) {
            match rows.iter_mut().find(|row| row.0 == value) {
                Some((_, Json::Int(n))) => *n += 1,
                _ => rows.push((value.into(), Json::Int(1))),
            }
        }
        Json::Dict(rows)
    };
    let summary = dict([
        ("total", Json::Int(data.len() as i64)),
        ("by_kind", count("kind")),
        ("by_tier", count("tier")),
    ]);
    Ok(dict([
        ("object", string("mios.capability.manifest")),
        ("ceiling", string("interactive")),
        ("summary", summary),
        ("data", Json::List(data)),
    ]))
}

fn rows(doc: &Json) -> &[Json] {
    match doc.get("data") {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

fn read_committed(path: &str) -> Outcome<(String, Json)> {
    let raw = std::fs::read_to_string(path)?;
    let doc = Json::parse(&raw)?;
    Ok((raw, doc))
}

fn capability_diffs(generated: &Json, committed: &Json) -> Vec<String> {
    let keyed = |doc| {
        let label = |row: &Json, key| row.get(key).map(json_text).unwrap_or_default();
        let key = |row| (label(row, "kind"), label(row, "name"));
        let rows = rows(doc).iter().map(|row| (key(row), row));
        rows.collect::<BTreeMap<_, _>>()
    };
    let (new, old) = (keyed(generated), keyed(committed));
    let mut diffs = Vec::new();
    for (kind, name) in new.keys().filter(|key| !old.contains_key(*key)) {
        diffs.push(format!("+ {kind}:{name} (in SSOT, missing from committed)"));
    }
    for (kind, name) in old.keys().filter(|key| !new.contains_key(*key)) {
        diffs.push(format!("- {kind}:{name} (committed, no longer in SSOT)"));
    }
    for (key, now) in &new {
        let Some(was) = old.get(key) else { continue };
        for what in ["tier", "platforms"] {
            let show = |row: &Json| json_repr(row.get(what).unwrap_or(&Json::Null));
            let sorted = |row: &Json| match row.get(what) {
                Some(Json::List(items)) => {
                    let mut items: Vec<_> = items.iter().map(json_text).collect();
                    items.sort();
                    items
                }
                other => filled(other).map(json_text).into_iter().collect(),
            };
            if sorted(now) != sorted(was) {
                let (was, now) = (show(was), show(now));
                diffs.push(format!("~ {}:{} {what} {was} -> {now}", key.0, key.1));
            }
        }
    }
    diffs
}

fn capabilities_main(args: &[String]) -> Outcome<i32> {
    support::quiet_pipe();
    if let Some(code) = support::standard_flags("mios-ai-capabilities-gen", CAPABILITIES_DOC, args)
    {
        return Ok(code);
    }
    let toml = env_or("MIOS_TOML", "/usr/share/mios/mios.toml".into());
    let out = env_or(
        "MIOS_CAPS_OUT",
        "/usr/share/mios/ai/v1/capabilities.generated.json".into(),
    );
    let doc = capabilities(&toml)?;
    let body = doc.pretty(2, false, false) + "\n";
    if !args.iter().any(|arg| arg == "--check") {
        std::fs::write(&out, &body).map_err(|e| format!("{out}: {e}"))?;
        let count = rows(&doc).len();
        println!("[caps-gen] wrote {count} capabilities -> {out}");
        return Ok(0);
    }
    let (raw, committed) = match read_committed(&out) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("[caps-gen] committed manifest unreadable ({out}): {e}");
            return Ok(1);
        }
    };
    let mut diffs = capability_diffs(&doc, &committed);
    if diffs.is_empty() && raw != body {
        diffs.push(
            "bytes differ from what write mode produces (summary/ceiling/formatting drift)".into(),
        );
    }
    if diffs.is_empty() {
        println!("[caps-gen] capability manifest in sync with SSOT");
        return Ok(0);
    }
    eprintln!("[caps-gen] capabilities.generated.json STALE vs mios.toml:");
    for diff in diffs.iter().take(30) {
        eprintln!("    {diff}");
    }
    eprintln!("[caps-gen] regenerate with: mios-ai-capabilities-gen");
    Ok(1)
}

fn manifest(toml_path: &str) -> Outcome<Json> {
    let doc = read_toml(toml_path)?;
    let entry = |(name, spec): (&String, &toml::Table)| {
        let filled = |key| spec.get(key).filter(|v| truthy(v));
        let trimmed = |key| filled(key).map(text).unwrap_or_default().trim().to_owned();
        let mut row = vec![
            ("name", string(name.as_str())),
            ("model_name", string(trimmed("model_name"))),
            ("section", string(field(spec, "section", "Misc"))),
            ("sig", string(field(spec, "sig", ""))),
            ("description", string(field(spec, "desc", ""))),
            ("tier", string(field(spec, "tier", "common"))),
            ("permission", string(field(spec, "permission", "read"))),
            ("hidden", Json::Bool(filled("hidden").is_some())),
        ];
        let group = trimmed("conflict_group");
        if !group.is_empty() {
            row.push(("conflict_group", string(group)));
        }
        if let Some(limit) = filled("parallel_limit").and_then(int).filter(|n| *n >= 1) {
            row.push(("parallel_limit", Json::Int(limit)));
        }
        Json::Dict(row.into_iter().map(|(k, v)| (k.into(), v)).collect())
    };
    let sorted: BTreeMap<_, _> = verbs(&doc).collect();
    let data: Vec<_> = sorted.into_iter().map(entry).collect();
    Ok(dict([
        ("object", string("mios.verb.catalog")),
        ("version", string("v1")),
        ("registry_kind", string("verb-catalog")),
        ("generated", Json::Bool(true)),
        ("source", string("/usr/share/mios/mios.toml#[verbs.*]")),
        ("count", Json::Int(data.len() as i64)),
        ("data", Json::List(data)),
    ]))
}

fn manifest_diffs(generated: &Json, committed: &Json) -> Vec<String> {
    if !matches!(committed, Json::Dict(_)) {
        return vec!["committed manifest missing or unparseable".into()];
    }
    let named = |doc| {
        let row = |row: &Json| Some((json_text(filled(row.get("name"))?), row.dumps(true, false)));
        rows(doc).iter().filter_map(row).collect::<BTreeMap<_, _>>()
    };
    let (new, old) = (named(generated), named(committed));
    let mut diffs = Vec::new();
    for name in new.keys().filter(|name| !old.contains_key(*name)) {
        diffs.push(format!(
            "+ verb '{name}' in SSOT but not in committed manifest"
        ));
    }
    for name in old.keys().filter(|name| !new.contains_key(*name)) {
        diffs.push(format!(
            "- verb '{name}' in committed manifest but not in SSOT"
        ));
    }
    for (name, row) in &new {
        if old.get(name).is_some_and(|was| was != row) {
            diffs.push(format!("~ verb '{name}' changed (regenerate the manifest)"));
        }
    }
    if committed.get("registry_kind").and_then(Json::as_str) != Some("verb-catalog") {
        diffs.push("committed manifest registry_kind != 'verb-catalog'".into());
    }
    diffs
}

fn manifest_main(args: &[String]) -> Outcome<i32> {
    support::quiet_pipe();
    if let Some(code) = support::standard_flags("mios-ai-manifest-gen", MANIFEST_DOC, args) {
        return Ok(code);
    }
    let named = |(i, arg): (usize, &String)| match arg.strip_prefix("--root") {
        Some("") => args.get(i + 1).cloned(),
        Some(rest) => rest.strip_prefix('=').map(str::to_owned),
        None => None,
    };
    let root = args.iter().enumerate().find_map(named);
    let root = root.unwrap_or_else(|| "/".into());
    let under = |path: &str| Path::new(&root).join(path).display().to_string();
    let toml = env_or("MIOS_TOML", under("usr/share/mios/mios.toml"));
    let out = env_or(
        "MIOS_VERB_MANIFEST",
        under("usr/share/mios/ai/v1/tools.generated.json"),
    );
    let doc = manifest(&toml)?;
    let count = rows(&doc).len();
    let body = doc.pretty(2, true, false) + "\n";
    if !args.iter().any(|arg| arg == "--check") {
        std::fs::write(&out, &body).map_err(|e| format!("{out}: {e}"))?;
        println!("[manifest-gen] wrote {out} ({count} verbs, registry_kind=verb-catalog).");
        return Ok(0);
    }
    let (raw, committed) = match read_committed(&out) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("[manifest-gen] FAIL: cannot read committed manifest {out}: {e}");
            return Ok(1);
        }
    };
    let mut diffs = manifest_diffs(&doc, &committed);
    if diffs.is_empty() && raw != body {
        diffs.push(
            "bytes differ from what write mode produces (formatting/whitespace drift)".into(),
        );
    }
    if diffs.is_empty() {
        println!("[manifest-gen] OK: {out} in sync ({count} verbs).");
        return Ok(0);
    }
    eprintln!("[manifest-gen] DRIFT: {out} is stale vs mios.toml [verbs.*]:");
    for diff in diffs.iter().take(40) {
        eprintln!("    {diff}");
    }
    eprintln!("[manifest-gen] regenerate with: mios-ai-manifest-gen");
    Ok(1)
}

// ---- AI-hint headers ----

const EXT: &str =
    " .md .sh .bash .py .toml .yaml .yml .container .service .path .timer .socket .mount \
.target .conf .te .fc .if .html .js .css .ps1 .rules .env .sql .jinja .j2 .repo .ini .cfg .network \
.volume .pod .build .image .kargs .bu .tmpl .in .preset .desktop .pp .spec .star .txt .gitignore \
.gitattributes .editorconfig .dockerignore .cron .sudoers .pam .mod .bat .cmd .rs .snap .psm1 .qml \
.nft .ks .template .defaults ";
const BASENAMES: &str = " Containerfile Dockerfile Justfile justfile Makefile Modelfile Kitfile \
.gitignore .gitattributes .dockerignore .editorconfig .bashrc .profile ";
/// These have no comment syntax.
const DATA_EXT: &str = " .json .jsonl .map .csv .tsv ";

/// Directories whose files stay header-free: caches and vendored copies, prompts a header would leak
/// into, and applied migrations and golden snapshots it would change.
const SKIP_DIR: &str = r"(?x)(^|/)(\.git|\.venv|venv|node_modules|site-packages|__pycache__|web_dist|
    dist|assets|\.cache|\.mypy_cache|\.pytest_cache|\.ruff_cache|target|
    base-qwen[^/]*|\.idea|\.vscode-test|finetune/venv|\.gemini|\.rustup|
    \.tmp\.driveupload|tr_clone|tr_remote|shellcheck-v[0-9.]+|
    \.agents|\.claude/commands|\.github/agents|commands/(claude|codex|copilot|spark)|
    usr/share/mios/open-webui/system-prompts|
    usr/share/mios/(vendored|extensions|postgres/migrations)|tests/templates/golden|
    docs/agy/w10-live-boot)(/|$)";
/// Binary formats, prompts, generated files and mirrored copies.
const SKIP_SUFFIX: &str = r"(?xi)
    \.(gguf|safetensors|bin|pt|pth|onnx|png|jpg|jpeg|gif|ico|webp|svg|woff2?|
    ttf|otf|so|o|a|zip|gz|xz|zst|tar|whl|pyc|wasm|pdf|mp4|mp3|lock)$|
    \.json\.tmpl$|
    (^|/)(\.mios/system-prompt\.md|\.prompt\.md|TASKS\.md|automation/lib/globals\.(sh|ps1)|
    usr/share/mios/(names\.generated\.txt|referenced_names\.txt|reference/env-baseline\.txt)|
    \.devcontainer/Containerfile|usr/share/mios/windows/MiOS-[^/]*\.cfg)$";

/// Which files take an AI-hint header, and how one is read and written.
pub struct Tagger {
    skip_dir: Regex,
    skip_suffix: Regex,
    ai_line: Regex,
    hint: Regex,
    wrapped: Regex,
    py_names: Vec<Regex>,
    sh_names: Vec<Regex>,
    imports: Vec<Regex>,
    refs: Vec<Regex>,
    /// Longest hint kept, in characters.
    cap: usize,
}

fn extension(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    match base.trim_start_matches('.').rfind('.') {
        Some(dot) => base[base.len() - base.trim_start_matches('.').len() + dot..].to_lowercase(),
        None => String::new(),
    }
}

fn listed(list: &str, name: &str) -> bool {
    !name.is_empty() && !name.contains(' ') && list.contains(&format!(" {name} "))
}

fn starts(path: &str, limit: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(limit).read_to_end(&mut bytes);
    }
    bytes
}

fn is_text(path: &str) -> bool {
    std::fs::File::open(path).is_ok() && !starts(path, 2048).contains(&0)
}

fn joined(root: &str, rel: &str) -> String {
    Path::new(root).join(rel).to_string_lossy().into_owned()
}

/// `[aihints.<tool>]` in the root's own mios.toml: the hints of compiled tools, by path.
fn registered_hints(root: &str) -> BTreeMap<String, String> {
    let doc = read_toml(&joined(root, "usr/share/mios/mios.toml")).unwrap_or_default();
    let row = |(_, row): (_, &toml::Table)| {
        let path = field(row, "path", "").trim().replace('\\', "/");
        let hint = clean(&field(row, "hint", ""), usize::MAX);
        Some((path.trim_start_matches('/').to_owned(), hint))
            .filter(|(path, hint)| !path.is_empty() && !hint.is_empty())
    };
    tables(&doc, "aihints").filter_map(row).collect()
}

/// One line, unquoted, at most `cap` characters.
fn clean(text: &str, cap: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    first(
        line.trim_matches(|c: char| matches!(c, '"' | '\'') || c.is_whitespace()),
        cap,
    )
}

/// `str.splitlines()`, but for the empty line after a final line break.
fn lines(text: &str) -> Vec<String> {
    text.replace("\r\n", "\n")
        .split(|c| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'))
        .map(str::to_owned)
        .collect()
}

impl Tagger {
    pub fn new(cap: usize) -> Outcome<Tagger> {
        let all = |patterns: &[&str]| {
            patterns
                .iter()
                .map(|p| Regex::new(p))
                .collect::<Result<_, _>>()
        };
        Ok(Tagger {
            skip_dir: Regex::new(SKIP_DIR)?,
            skip_suffix: Regex::new(SKIP_SUFFIX)?,
            ai_line: Regex::new(r"(?i)^[#/<!;\-*\s]*AI-(?:hint|related|functions):.*?(-->)?\s*$")?,
            hint: Regex::new(r"(?i)AI-hint:\s*(.+?)\s*(?:-->)?\s*$")?,
            wrapped: Regex::new(r"^[#/<!;\-*\s]*\s{2,}(\S.*)")?,
            py_names: all(&[
                r"(?m)^\s*(?:async\s+)?def\s+([a-zA-Z_]\w*)",
                r"(?m)^\s*(class\s+[A-Z]\w*)",
            ])?,
            sh_names: all(&[
                r"(?m)^\s*(?:function\s+)?([a-zA-Z_][\w-]*)\s*\(\)\s*\{?",
                r"(?m)^\s*function\s+([a-zA-Z_][\w-]*)",
            ])?,
            imports: all(&[r"(?m)^\s*from\s+([\w.]+)\s+import|^\s*import\s+([\w.]+)"])?,
            refs: all(&[
                r"(?:source|\.)\s+([/\w.\-]+\.(?:sh|bash))",
                r"(/usr/(?:lib|libexec|share)/mios/[\w./\-]+|/etc/mios/[\w./\-]+)",
                r"\b(mios-[\w-]+)\b",
                r"\b([\w-]+\.(?:service|container|timer|socket|target|mount))\b",
                r"(localhost:\d{2,5})",
            ])?,
            cap,
        })
    }

    pub fn indexable(&self, path: &str) -> bool {
        let base = path.rsplit('/').next().unwrap_or(path);
        let ext = extension(path);
        !self.skip_suffix.is_match(path)
            && !listed(DATA_EXT, &ext)
            && (listed(EXT, &ext)
                || listed(BASENAMES, base)
                || (ext.is_empty() && starts(path, 2) == b"#!"))
    }

    /// The hint in the first 40 lines of `head` with its wrapped lines, or "".
    pub fn existing_hint(&self, head: &str) -> String {
        let bare = |s: &str| s.trim().trim_end_matches(['-', '>']).trim().to_owned();
        let lines = lines(head);
        let mut lines = lines.iter().take(40);
        let Some(found) = lines.find_map(|line| self.hint.captures(line)) else {
            return String::new();
        };
        let mut parts = vec![bare(&found[1])];
        for line in lines {
            match self.wrapped.captures(line) {
                Some(more) if !self.ai_line.is_match(line) => parts.push(bare(&more[1])),
                _ => break,
            }
        }
        clean(&parts.join(" "), self.cap)
    }

    /// Every taggable file under `root`: registered binaries first, then the tracked files, or all files outside git.
    pub fn walk(&self, root: &str) -> Vec<String> {
        let mut out: Vec<String> = registered_hints(root)
            .keys()
            .map(|rel| joined(root, rel))
            .filter(|path| Path::new(path).is_file() && !is_text(path))
            .collect();
        // git and Path read "" as the current directory: an unset variable must not tag that.
        if root.is_empty() {
            return out;
        }
        let listed = support::run(&["git", "-C", root, "ls-files", "-z"], None, None);
        match listed {
            Ok(done) if done.code == 0 => {
                let names = String::from_utf8_lossy(&done.stdout);
                let kept = |rel: &&str| !rel.is_empty() && !self.skip_dir.is_match(rel);
                let mut names: Vec<_> = names.split('\0').filter(kept).collect();
                names.sort_unstable();
                let paths = names.iter().map(|rel| joined(root, rel));
                out.extend(paths.filter(|path| self.taggable(path)));
            }
            _ => self.descend(root, &mut out),
        }
        out
    }

    fn taggable(&self, path: &str) -> bool {
        Path::new(path).is_file() && self.indexable(path) && is_text(path)
    }

    fn descend(&self, dir: &str, out: &mut Vec<String>) {
        if self.skip_dir.is_match(dir) {
            return;
        }
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        let mut entries: Vec<_> = entries
            .map(|e| (e.file_type().is_ok_and(|t| t.is_dir()), e.file_name()))
            .collect();
        entries.sort();
        for (is_dir, name) in entries {
            let path = joined(dir, &name.to_string_lossy());
            if is_dir {
                self.descend(&path, out);
            } else if self.taggable(&path) {
                out.push(path);
            }
        }
    }

    /// `raw` with `block` in place of its AI header, or where one belongs; line endings and BOM are kept.
    fn retag(&self, raw: &[u8], style: &str, block: &str) -> Vec<u8> {
        let (bom, raw) = match raw.strip_prefix(b"\xef\xbb\xbf") {
            Some(rest) => (true, rest),
            None => (false, raw),
        };
        let crlf = raw[..raw.len().min(65536)]
            .windows(2)
            .any(|pair| pair == b"\r\n");
        let text = String::from_utf8_lossy(raw).replace("\r\n", "\n");
        let mut all: Vec<&str> = text.split('\n').collect();
        let at = if let Some(start) = all.iter().position(|line| self.ai_line.is_match(line)) {
            let header = |line: &&&str| {
                self.ai_line.is_match(line)
                    || self.wrapped.is_match(line)
                    || matches!(line.trim(), "-->" | "*/")
            };
            let length = all[start..].iter().take_while(header).count();
            all.drain(start..start + length);
            start
        } else if all[0].trim_start().starts_with("#!") {
            1
        } else if style == "md" && all[0].trim() == "---" {
            let close = all.iter().take(80).skip(1).position(|l| l.trim() == "---");
            close.map_or(0, |i| i + 2)
        } else {
            0
        };
        all.insert(at, block);
        let mut body = all.join("\n");
        if crlf {
            body = body.replace('\n', "\r\n");
        }
        let mark = if bom { "\u{feff}" } else { "" };
        [mark.as_bytes(), body.as_bytes()].concat()
    }

    fn functions(&self, content: &str, path: &str) -> String {
        let py = path.ends_with(".py");
        let mut names = captures(content, if py { &self.py_names } else { &self.sh_names });
        names.retain(|name| !name.starts_with("_test"));
        let names = names.iter().map(|name| clean(name, usize::MAX)).collect();
        distinct(names, 12)
    }

    /// The modules, scripts, paths, units and local ports `content` names.
    fn related(&self, content: &str, path: &str) -> String {
        let mut names = Vec::new();
        if path.ends_with(".py") {
            names = captures(content, &self.imports);
            names.retain(|name| name.starts_with("mios") || name.starts_with('.'));
        }
        names.extend(captures(content, &self.refs));
        let own = path.rsplit('/').next();
        names.retain(|name| Some(name.as_str()) != own);
        distinct(names, 10)
    }

    /// A hint from the file itself: front matter, docstring or leading comment.
    fn description(&self, head: &str, path: &str) -> Outcome<String> {
        let lines = lines(head);
        if lines[0].trim() == "---" {
            let key = Regex::new(r"^\s*description:\s*(.+)")?;
            let matter = lines.iter().take(60).skip(1);
            for line in matter.take_while(|line| line.trim() != "---") {
                if let Some(found) = key.captures(line) {
                    return Ok(clean(&found[1], self.cap));
                }
            }
        }
        if path.ends_with(".py") {
            let doc = Regex::new(r#"(?sm)^\s*[ru]?(?:"""(.+?)"""|'''(.+?)''')"#)?;
            if let Some(body) = doc.captures(head).and_then(|c| c.get(1).or(c.get(2))) {
                return Ok(clean(body.as_str(), self.cap));
            }
        }
        let label = Regex::new(r"(?i)AI-(hint|related|functions):")?;
        let bare_path = Regex::new(r"^[\w/.\-]+$")?;
        let mut started = false;
        for line in lines.iter().take(30).map(|line| line.trim()) {
            if !started
                && (line.starts_with("#!") || matches!(line, "" | "---") || label.is_match(line))
            {
                continue;
            }
            let marks = ["# ", "// ", "* ", "-- ", "<!-- "];
            if marks.iter().any(|m| line.starts_with(m)) || matches!(line, "#" | "//") {
                started = true;
                let line = line.trim_start_matches(['#', '/', '*', '-', '<', '!', ' ']);
                let line = clean(line.trim_end_matches(['-', '>']), self.cap);
                if !line.is_empty() && !line.contains("://") && !bare_path.is_match(&line) {
                    return Ok(line);
                }
            } else if started {
                break;
            }
        }
        Ok(String::new())
    }
}

/// Every capture of `patterns` in `content`, one pattern after the other.
fn captures(content: &str, patterns: &[Regex]) -> Vec<String> {
    let found = patterns.iter().flat_map(|p| p.captures_iter(content));
    let groups = found.filter_map(|c| c.iter().skip(1).flatten().next());
    groups.map(|m| m.as_str().to_owned()).collect()
}

fn distinct(names: Vec<String>, limit: usize) -> String {
    let mut seen = BTreeSet::new();
    let fresh = names.into_iter().filter(|name| seen.insert(name.clone()));
    fresh.take(limit).collect::<Vec<_>>().join(", ")
}

fn style(path: &str) -> &'static str {
    match extension(path).as_str() {
        ".md" | ".html" => "md",
        ".css" => "slashstar",
        ".js" | ".rs" | ".qml" => "slash",
        ".sql" => "dashdash",
        _ => "hash",
    }
}

fn block(style: &str, hint: &str, related: &str, functions: &str) -> String {
    let rows = [
        ("AI-hint", hint),
        ("AI-related", related),
        ("AI-functions", functions),
    ];
    let (open, join, close) = match style {
        "md" => ("<!-- ", "\n     ", " -->"),
        "slashstar" => ("/* ", " */\n/* ", " */"),
        "slash" => ("// ", "\n// ", ""),
        "dashdash" => ("-- ", "\n-- ", ""),
        _ => ("# ", "\n# ", ""),
    };
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| !row.1.is_empty())
        .map(|row| format!("{}: {}", row.0, row.1))
        .collect();
    format!("{open}{}{close}", rows.join(join))
}

const TEACHER_PROMPT: &str =
    "You document a codebase FOR AI AGENTS. Write ONE dense line (<=240 chars) \
stating WHAT THE FILE IS and its ROLE/USE in the MiOS system -- for a \
script/tool/config, what an agent would use it for or what it controls. Be \
concrete (name the component/port/effect), not generic. No preamble, no file \
name, no quotes, no markdown -- just the one line.";

fn teacher_hint(
    endpoint: &str,
    model: &str,
    path: &str,
    head: &str,
    cap: usize,
) -> Outcome<String> {
    let rel = path.split_once("/mnt/c/").map_or(path, |p| p.1);
    let head = first(head, 2400);
    let ask = format!("Path: {rel}\n\nFirst lines:\n{head}\n\nOne-line AI-hint:");
    let say = |role, content| dict([("role", string(role)), ("content", string(content))]);
    let payload = dict([
        ("model", string(model)),
        ("stream", Json::Bool(false)),
        ("temperature", Json::Float(0.0)),
        (
            "messages",
            Json::List(vec![say("system", TEACHER_PROMPT), say("user", &ask)]),
        ),
        (
            "chat_template_kwargs",
            dict([("enable_thinking", Json::Bool(false))]),
        ),
        ("max_tokens", Json::Int(160)),
    ]);
    let reply = support::http(
        "POST",
        &format!("{}/v1/chat/completions", endpoint.trim_end_matches('/')),
        &[("Content-Type", "application/json")],
        Some(payload.dumps(false, true).as_bytes()),
        Duration::from_secs(90),
    )?;
    if reply.status >= 400 {
        return Err(format!("HTTP Error {}", reply.status).into());
    }
    let body = Json::parse(&String::from_utf8(reply.body)?)?;
    Ok(clean(&said(&body)?, cap))
}

/// The first line of a chat reply, "" when it says nothing; a reply of another shape is an error.
fn said(body: &Json) -> Outcome<String> {
    let odd = || "the teacher's reply is not a chat completion";
    if !matches!(body, Json::Dict(_)) {
        return Err(odd().into());
    }
    let message = match filled(body.get("choices")) {
        None => None,
        Some(Json::List(choices)) => match &choices[0] {
            choice @ Json::Dict(_) => filled(choice.get("message")),
            _ => return Err(odd().into()),
        },
        Some(_) => return Err(odd().into()),
    };
    let text = match message {
        None => None,
        Some(row @ Json::Dict(_)) => {
            filled(row.get("content")).or_else(|| filled(row.get("reasoning_content")))
        }
        Some(_) => return Err(odd().into()),
    };
    let text = match text {
        None => "",
        Some(text) => text.as_str().ok_or_else(odd)?,
    };
    Ok(text.trim().lines().next().unwrap_or_default().to_owned())
}

const TAG_HELP: &str = "\
usage: mios-ai-tag [-h] [--root ROOT] [--dry-run] [--no-llm] [--limit LIMIT]
                   [--manifest MANIFEST] [--hints-json HINTS_JSON]
                   [--selftest] [--teacher-endpoint TEACHER_ENDPOINT]
                   [--teacher-model TEACHER_MODEL]

options:
  -h, --help            show this help message and exit
  --root ROOT
  --dry-run
  --no-llm
  --limit LIMIT
  --manifest MANIFEST
  --hints-json HINTS_JSON
  --selftest            Run internal self-tests
  --teacher-endpoint TEACHER_ENDPOINT
  --teacher-model TEACHER_MODEL";

fn tag_main(args: &[String]) -> Outcome<i32> {
    const NAME: &str = "mios-ai-tag";
    let options = [
        ("--root", true),
        ("--dry-run", false),
        ("--no-llm", false),
        ("--limit", true),
        ("--manifest", true),
        ("--hints-json", true),
        ("--selftest", false),
        ("--teacher-endpoint", true),
        ("--teacher-model", true),
    ];
    let args = match arguments(NAME, TAG_HELP, args, &options, false) {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    let limit = match args.int("--limit") {
        Ok(limit) => limit.filter(|n| *n != 0),
        Err(e) => return Ok(refuse(NAME, TAG_HELP, &e)),
    };
    if args.has("--selftest") {
        selftest()?;
        eprintln!("mios-ai-tag: --selftest passed (6/6 tests green)");
        return Ok(0);
    }
    let roots = args.all("--root");
    if roots.is_empty() {
        let missing = "the following arguments are required: --root (unless --selftest is passed)";
        return Ok(refuse(NAME, TAG_HELP, missing));
    }
    // A missing SSOT must not stop tagging.
    let config = support::config().unwrap_or(toml::Value::Table(Default::default()));
    let cap = at(&config, "ai_tag.hint_max_chars").and_then(int);
    let cap = cap.and_then(|n| usize::try_from(n).ok()).unwrap_or(3000);
    let endpoint = args.last("--teacher-endpoint").unwrap_or_else(|| {
        let set = std::env::var("MIOS_AI_TEACHER_ENDPOINT").unwrap_or_default();
        if !set.is_empty() {
            return set;
        }
        let key = at(&config, "ai_tag.teacher_port_key").map_or("llm_light".into(), text);
        let port = at(&config, "ports").and_then(|ports| ports.get(key));
        format!("http://localhost:{}", port.map_or("8500".into(), text))
    });
    let model = args.last("--teacher-model").unwrap_or_else(|| {
        let own = at(&config, "ai_tag.teacher_model").filter(|v| truthy(v));
        let offered = at(&config, "ai.available_models").and_then(|v| v.get(0));
        own.or(offered).map(text).unwrap_or_default()
    });

    let mut hints = BTreeMap::new();
    if let Some(path) = args.last("--hints-json").filter(|p| Path::new(p).exists()) {
        let Json::Dict(rows) = Json::parse(&std::fs::read_to_string(&path)?)? else {
            return Err(format!("{path}: not a JSON object").into());
        };
        for (name, hint) in rows.iter().filter(|row| filled(Some(&row.1)).is_some()) {
            let hint = hint.as_str();
            let hint = hint.ok_or_else(|| format!("{path}: the hint for {name} is not text"))?;
            hints.insert(name.clone(), clean(hint, cap));
        }
    }
    let mut done = BTreeSet::new();
    let mut journal = None;
    if let Some(path) = args.last("--manifest").filter(|p| !p.is_empty()) {
        if Path::new(&path).exists() {
            let text = std::fs::read_to_string(&path)?;
            let rows = text.lines().map(str::trim).filter(|line| !line.is_empty());
            done.extend(rows.map(str::to_owned));
        }
        if !args.has("--dry-run") {
            let mut open = std::fs::OpenOptions::new();
            journal = Some(open.append(true).create(true).open(path)?);
        }
    }

    let tagger = Tagger::new(cap)?;
    let mut files: Vec<_> = roots.iter().flat_map(|root| tagger.walk(root)).collect();
    files.retain(|path| !done.contains(path));
    support::quiet_pipe();
    let (mut tagged, mut reused, mut generated) = (0, 0, 0);
    let (mut gaps, mut errors, mut overridden) = (0, 0, 0);
    for path in &files {
        if limit.is_some_and(|limit| tagged >= limit) {
            break;
        }
        let Ok(raw) = std::fs::read(path) else {
            errors += 1;
            continue;
        };
        // A registered binary: a header written into it would destroy it.
        if raw.iter().take(2048).any(|b| *b == 0) {
            gaps += 1;
            continue;
        }
        let content = String::from_utf8_lossy(&raw);
        let head = first(&content, 8192);
        let mut hint = tagger.existing_hint(&head);
        if let Some(given) = hints.get(path) {
            hint.clone_from(given);
            overridden += 1;
        } else if !hint.is_empty() {
            reused += 1;
        } else if args.has("--no-llm") {
            hint = tagger.description(&head, path)?;
        } else {
            match teacher_hint(&endpoint, &model, path, &head, cap) {
                Ok(line) => {
                    generated += i64::from(!line.is_empty());
                    hint = line;
                }
                Err(e) => {
                    eprintln!("[ai-tag] WARN gen {path}: {e}");
                    hint = tagger.description(&head, path)?;
                }
            }
        }
        if hint.is_empty() {
            gaps += 1;
            continue;
        }
        let style = style(path);
        let (related, functions) = (
            tagger.related(&content, path),
            tagger.functions(&content, path),
        );
        let block = block(style, &hint, &related, &functions);
        tagged += 1;
        if args.has("--dry-run") {
            println!("{path}:\n    {}", block.replace('\n', "\n    "));
            continue;
        }
        let written = std::fs::write(path, tagger.retag(&raw, style, &block)).and_then(|()| {
            let row = format!("{path}\n");
            journal
                .as_mut()
                .map_or(Ok(()), |j| j.write_all(row.as_bytes()))
        });
        if let Err(e) = written {
            eprintln!("[ai-tag] WARN write {path}: {e}");
            errors += 1;
        }
        if tagged % 50 == 0 {
            println!("[ai-tag] {tagged} tagged ...");
        }
    }
    let mut stats = vec![
        ("pending", files.len() as i64),
        ("tagged", tagged),
        ("reused_hint", reused),
        ("generated", generated),
        ("skipped_resume", done.len() as i64),
        ("gap", gaps),
        ("errors", errors),
    ];
    if overridden > 0 {
        stats.push(("overridden", overridden));
    }
    let stats = stats.into_iter().map(|(k, n)| (k.into(), Json::Int(n)));
    println!("{}", Json::Dict(stats.collect()).pretty(2, false, true));
    Ok(0)
}

fn selftest() -> Outcome<()> {
    let tagger = Tagger::new(3000)?;
    let cases = [
        (
            "shebang",
            "hash",
            "# AI-hint: a",
            "#!/bin/bash\necho\n",
            "#!/bin/bash\n# AI-hint: a\necho\n",
        ),
        (
            "BOM",
            "hash",
            "# AI-hint: a",
            "\u{feff}# code\n",
            "\u{feff}# AI-hint: a\n# code\n",
        ),
        (
            "CRLF",
            "hash",
            "# AI-hint: a\n# AI-related: b",
            "#!/bin/sh\r\nx\r\n",
            "#!/bin/sh\r\n# AI-hint: a\r\n# AI-related: b\r\nx\r\n",
        ),
        (
            "front matter",
            "md",
            "<!-- AI-hint: a -->",
            "---\ntitle: d\n---\n# C\n",
            "---\ntitle: d\n---\n<!-- AI-hint: a -->\n# C\n",
        ),
        (
            "wrapped hint",
            "hash",
            "# AI-hint: a",
            "# AI-hint: first part\n#          second part\n# AI-related: foo\ncode()\n",
            "# AI-hint: a\ncode()\n",
        ),
    ];
    for (name, style, block, before, after) in cases {
        if tagger.retag(before.as_bytes(), style, block) != after.as_bytes() {
            return Err(format!("{name} failed").into());
        }
    }
    if tagger.existing_hint(cases[4].3) != "first part second part" {
        return Err("hint collection failed".into());
    }
    for (path, want) in [
        (".agents/skills/x/SKILL.md", false),
        ("/srv/MiOS/commands/codex/goal.md", false),
        ("usr/share/mios/vendored/k3s/k3s-install.sh", false),
        (".prompt.MD", false),
        ("/srv/MiOS/automation/lib/globals.sh", false),
        ("tests/templates/golden/bash.snap", false),
        ("usr/lib/mios/agents/router.py", true),
        ("/srv/MiOS/usr/share/mios/agents/run.sh", true),
        ("automation/lib/common.sh", true),
        ("docs/design/w10-live-boot/notes.md", true),
    ] {
        if (tagger.indexable(path) && !tagger.skip_dir.is_match(path)) != want {
            return Err(format!("{path}: taggable must be {want}").into());
        }
    }
    Ok(())
}

const COVERAGE_HELP: &str = "\
usage: mios-ai-hint-coverage [-h] [--root ROOT] [--max-untagged MAX_UNTAGGED]
                             [--tagger TAGGER] [--json] [--list]

options:
  -h, --help            show this help message and exit
  --root ROOT           repo/system root to scan (repeatable; default: cwd)
  --max-untagged MAX_UNTAGGED
                        ratchet ceiling override (max permitted untagged
                        files)
  --tagger TAGGER       accepted and ignored: the tagger is built in
  --json                machine-readable summary
  --list                always print the untagged file list";

/// The most untagged files allowed and where that came from: environment, then [ai_tag].max_untagged of the
/// highest layer that sets it, then no ceiling, so a bare checkout only reports.
fn ceiling(roots: &[String]) -> (i64, &'static str) {
    let env = std::env::var("MIOS_AITAG_MAX_UNTAGGED").unwrap_or_default();
    if let Ok(limit) = env.trim().parse() {
        return (limit, "env MIOS_AITAG_MAX_UNTAGGED");
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let mut layers = vec!["/usr/share/mios/mios.toml".to_owned()];
    layers.extend(roots.iter().map(|r| joined(r, "usr/share/mios/mios.toml")));
    layers.push("/etc/mios/mios.toml".into());
    layers.push(format!("{home}/.config/mios/mios.toml"));
    let set = layers.iter().rev().find_map(|path| {
        let value = read_toml(path)
            .ok()?
            .get("ai_tag")?
            .get("max_untagged")?
            .clone();
        (value.as_str() != Some("")).then_some(value)
    });
    match set.as_ref().and_then(int) {
        Some(limit) => (limit, "[ai_tag].max_untagged"),
        None => (
            1_000_000_000,
            "fallback (report-only: no ceiling configured)",
        ),
    }
}

/// The paths git ignores, which are not shipped; none when git cannot say.
fn ignored(paths: &[String], root: &str) -> BTreeSet<String> {
    let argv = ["git", "-C", root, "check-ignore", "-z", "--stdin"];
    let input = paths.join("\0");
    match support::run(&argv, Some(input.as_bytes()), Some(Duration::from_secs(20))) {
        Ok(done) if done.code == 0 => String::from_utf8_lossy(&done.stdout)
            .split('\0')
            .map(str::to_owned)
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// The first 8192 characters, with every line break as "\n".
fn read_head(path: &str) -> String {
    let text = String::from_utf8_lossy(&starts(path, 2 * 4 * 8192)).replace("\r\n", "\n");
    first(&text.replace('\r', "\n"), 8192)
}

fn coverage_main(args: &[String]) -> Outcome<i32> {
    const NAME: &str = "mios-ai-hint-coverage";
    let options = [
        ("--root", true),
        ("--max-untagged", true),
        ("--tagger", true),
        ("--json", false),
        ("--list", false),
    ];
    let args = match arguments(NAME, COVERAGE_HELP, args, &options, false) {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    let set = match args.int("--max-untagged") {
        Ok(set) => set,
        Err(e) => return Ok(refuse(NAME, COVERAGE_HELP, &e)),
    };
    let mut roots = args.all("--root");
    if roots.is_empty() {
        roots.push(".".into());
    }
    let tagger = Tagger::new(usize::MAX)?;
    let mut paths: Vec<_> = roots.iter().flat_map(|root| tagger.walk(root)).collect();
    let skipped = ignored(&paths, &roots[0]);
    paths.retain(|path| !skipped.contains(path));
    let registered = registered_hints(&roots[0]);
    let total = paths.len();
    let mut missing = paths;
    missing.retain(|path| {
        let rel = Path::new(path).strip_prefix(&roots[0]).ok();
        let rel = rel.and_then(Path::to_str).unwrap_or(path);
        tagger.existing_hint(&read_head(path)).is_empty() && !registered.contains_key(rel)
    });
    missing.sort();
    let (ceiling, source) = set.map_or_else(|| ceiling(&roots), |n| (n, "--max-untagged"));
    let untagged = missing.len();
    let tagged = total - untagged;
    let percent = if total > 0 {
        100.0 * tagged as f64 / total as f64
    } else {
        100.0
    };
    let over = untagged as i64 > ceiling;
    support::quiet_pipe();
    if args.has("--json") {
        let report = dict([
            ("tagged", Json::Int(tagged as i64)),
            ("total", Json::Int(total as i64)),
            ("untagged", Json::Int(untagged as i64)),
            (
                "coverage_pct",
                Json::Float(format!("{percent:.2}").parse()?),
            ),
            ("ceiling", Json::Int(ceiling)),
            ("ceiling_source", string(source)),
            ("ok", Json::Bool(!over)),
            (
                "missing",
                Json::List(missing.into_iter().map(Json::Str).collect()),
            ),
            ("tagger", string("mios-ai-tag")),
        ]);
        println!("{}", report.pretty(2, false, true));
    } else {
        println!("[ai-hint-coverage] tagged={tagged}/{total} ({percent:.2}%) untagged={untagged} ceiling={ceiling} [{source}]");
        if (over || args.has("--list")) && untagged > 0 {
            println!("[ai-hint-coverage] untagged taggable files:");
            for path in &missing {
                println!("    {path}");
            }
        }
    }
    if over {
        eprintln!("[ai-hint-coverage] FAIL: {untagged} untagged > ceiling {ceiling}. Tag new files with `mios-ai-tag`, or (only for prompt/data files that must stay header-free) raise [ai_tag].max_untagged.");
    }
    Ok(i32::from(over))
}

// ---- app search ----

const SEARCH_HELP: &str = "\
usage: mios-app-search [-h] [--limit LIMIT] [--json] query [query ...]

positional arguments:
  query          natural-language query

options:
  -h, --help     show this help message and exit
  --limit LIMIT
  --json         emit raw JSON";

/// `urllib.parse.quote(text)`
fn url_quote(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn search(query: &str, limit: i64) -> Outcome<Json> {
    let base = std::env::var("MIOS_AGENT_PIPE_URL").unwrap_or_else(|_| {
        let config = support::config().ok();
        let port = config.as_ref().and_then(|c| at(c, "ports.agent_pipe"));
        format!("http://localhost:{}", port.map_or("8700".into(), text))
    });
    let base = base.trim_end_matches('/');
    let url = format!(
        "{base}/v1/app-search?query={}&limit={limit}",
        url_quote(query)
    );
    let reply = support::http("GET", &url, &[], None, Duration::from_secs(60))?;
    if reply.status >= 400 {
        return Err(format!("HTTP Error {}", reply.status).into());
    }
    Json::parse(&String::from_utf8_lossy(&reply.body))
}

fn hit_line(hit: &Json) -> String {
    let show = |key| hit.get(key).map(json_text).unwrap_or_default();
    let score = match hit.get("score") {
        Some(Json::Float(score)) => *score,
        Some(Json::Int(score)) => *score as f64,
        _ => 0.0,
    };
    let (category, name) = (show("category"), show("name"));
    let about = first(&show("description"), 70);
    format!("  [{category:<14}] {name:<28}  score={score:.3}  {about}")
}

fn search_main(args: &[String]) -> Outcome<i32> {
    const NAME: &str = "mios-app-search";
    let options = [("--limit", true), ("--json", false)];
    let args = match arguments(NAME, SEARCH_HELP, args, &options, true) {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    let limit = match args.int("--limit") {
        Ok(limit) => limit.unwrap_or(5),
        Err(e) => return Ok(refuse(NAME, SEARCH_HELP, &e)),
    };
    let query = args.words.join(" ");
    let data = search(&query, limit).map_err(|e| format!("agent-pipe unreachable: {e}"))?;
    support::quiet_pipe();
    if args.has("--json") {
        println!("{}", data.dumps(false, true));
        return Ok(0);
    }
    if !matches!(data, Json::Dict(_)) {
        return Err("agent-pipe did not answer with a JSON object".into());
    }
    match filled(data.get("hits")) {
        Some(Json::List(hits)) => hits.iter().for_each(|hit| println!("{}", hit_line(hit))),
        _ => {
            let size = data.get("inventory_size").map_or("0".into(), json_text);
            let query = quoted(&query);
            eprintln!("{NAME}: no hits for {query} (inventory_size={size})");
            return Ok(2);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, body: &str) -> String {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        path.display().to_string()
    }

    const SSOT: &str = r#"
[verbs.b]
section = "s"
permission = "Write"
desc = "é"
hidden = 1
parallel_limit = "3"
conflict_group = " g "
[verbs.button]
label = "x"
[verbs.bad]
section = "s"
permission = "root"
[recipes.r]
windows = "dir"
linux = ""
permission = "interactive"
"#;

    #[test]
    fn capabilities_match_the_python_projection() {
        let dir = tempfile::tempdir().unwrap();
        let toml = write(dir.path(), "mios.toml", SSOT);
        let skill = |file: &str, body| write(dir.path(), &format!("skills/{file}"), body);
        skill("1.json", r#"{"name":"loop1","steps":[{"verb":"loop2"}]}"#);
        skill(
            "2.json",
            r#"{"name":"loop2","body":{"steps":[{"verb":"loop1"},{"verb":"b"},4]}}"#,
        );
        skill("3.json", r#"{"steps":[{"verb":"bad"}]}"#);
        skill("4.json", r#"{"steps":[{"verb":"missing"}]}"#);
        skill("5.json", "not json");
        let doc = capabilities(&toml).unwrap();
        assert_eq!(
            doc.dumps(false, false),
            r#"{"object": "mios.capability.manifest", "ceiling": "interactive", "summary": {"total": 4, "by_kind": {"recipe": 1, "skill": 2, "verb": 1}, "by_tier": {"interactive": 3, "Write": 1}}, "data": [{"name": "r", "kind": "recipe", "tier": "interactive", "platforms": ["windows"], "description": ""}, {"name": "loop1", "kind": "skill", "tier": "interactive", "uses": ["loop2"], "description": ""}, {"name": "loop2", "kind": "skill", "tier": "interactive", "uses": ["loop1", "b"], "description": ""}, {"name": "b", "kind": "verb", "tier": "Write", "description": "é"}]}"#
        );
        assert!(capability_diffs(&doc, &doc).is_empty());
        let old =
            r#"{"data":[{"kind":"verb","name":"b","tier":"read"},{"kind":"verb","name":"gone"}]}"#;
        let diffs = capability_diffs(&doc, &Json::parse(old).unwrap());
        assert_eq!(diffs.len(), 5);
        assert_eq!(diffs[3], "- verb:gone (committed, no longer in SSOT)");
        assert_eq!(diffs[4], "~ verb:b tier 'read' -> 'Write'");
        skill("6.json", r#"{"steps":7}"#);
        assert!(capabilities(&toml).is_err());
        assert!(capabilities("/no/such/mios.toml").is_err());
    }

    #[test]
    fn verb_manifest_matches_the_python_projection() {
        let dir = tempfile::tempdir().unwrap();
        let doc = manifest(&write(dir.path(), "mios.toml", SSOT)).unwrap();
        assert_eq!(
            doc.dumps(true, false),
            r#"{"count": 2, "data": [{"conflict_group": "g", "description": "é", "hidden": true, "model_name": "", "name": "b", "parallel_limit": 3, "permission": "Write", "section": "s", "sig": "", "tier": "common"}, {"description": "", "hidden": false, "model_name": "", "name": "bad", "permission": "root", "section": "s", "sig": "", "tier": "common"}], "generated": true, "object": "mios.verb.catalog", "registry_kind": "verb-catalog", "source": "/usr/share/mios/mios.toml#[verbs.*]", "version": "v1"}"#
        );
        let old = r#"{"data":[{"name":"b"},{"name":"c"}]}"#;
        assert_eq!(
            manifest_diffs(&doc, &Json::parse(old).unwrap()),
            [
                "+ verb 'bad' in SSOT but not in committed manifest",
                "- verb 'c' in committed manifest but not in SSOT",
                "~ verb 'b' changed (regenerate the manifest)",
                "committed manifest registry_kind != 'verb-catalog'",
            ]
        );
    }

    #[test]
    fn headers_are_read_and_written_as_before() {
        selftest().unwrap();
        let tagger = Tagger::new(3000).unwrap();
        assert!(tagger.walk("").is_empty());
        assert_eq!(tagger.existing_hint("-- AI-hint: \"\"\nselect 1;\n"), "");
        let script = "#!/bin/bash\n# Does a thing: starts mios-foo.service on localhost:8080\nfoo() {\n :; }\nfunction bar-x {\n}\nsource ./lib/x.sh\n";
        let hint = tagger.description(script, "run").unwrap();
        assert_eq!(
            block("hash", &hint, &tagger.related(script, "run"), &tagger.functions(script, "run")),
            "# AI-hint: Does a thing: starts mios-foo.service on localhost:8080\n# AI-related: ./lib/x.sh, mios-foo, mios-foo.service, localhost:8080\n# AI-functions: foo, bar-x"
        );
        let module = "\"\"\"Doc string\n here.\"\"\"\nfrom mios_toml import x\nimport .y\nimport os\nclass Ab:\n  async def go(self): pass\n  def _test(self): pass\n";
        let hint = tagger.description(module, "m.py").unwrap();
        assert_eq!(
            block("md", &hint, &tagger.related(module, "m.py"), &tagger.functions(module, "m.py")),
            "<!-- AI-hint: Doc string here.\n     AI-related: mios_toml, .y\n     AI-functions: go, class Ab -->"
        );
    }

    #[test]
    fn only_a_chat_completion_gives_a_hint() {
        let read = |body: &str| said(&Json::parse(body).unwrap());
        for (body, hint) in [
            (r#"{"choices":[{"message":{"content":"\n a\nb"}}]}"#, "a"),
            (
                r#"{"choices":[{"message":{"content":null,"reasoning_content":"r"}}]}"#,
                "r",
            ),
            (r#"{"choices":[{"message":null}]}"#, ""),
            (r#"{"choices":[]}"#, ""),
            ("{}", ""),
        ] {
            assert_eq!(read(body).unwrap(), hint);
        }
        for body in [
            "[1]",
            r#"{"choices":5}"#,
            r#"{"choices":[null]}"#,
            r#"{"choices":[{"message":"x"}]}"#,
            r#"{"choices":[{"message":{"content":5}}]}"#,
        ] {
            assert!(read(body).is_err(), "{body}");
        }
    }

    #[test]
    fn a_new_untagged_file_breaks_the_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        let ssot = "# AI-hint: x\n[aihints.foo]\npath = '/usr/lib/foo'\nhint = 'binary'\n";
        write(dir.path(), "usr/share/mios/mios.toml", ssot);
        write(dir.path(), "usr/lib/foo", "ELF\0");
        write(dir.path(), "dist/skipped.sh", "x");
        write(dir.path(), "data.json", "{}");
        let run =
            || coverage_main(&["--root", &root, "--max-untagged=0"].map(String::from)).unwrap();
        assert_eq!(run(), 0);
        write(dir.path(), "new.sh", "x");
        assert_eq!(run(), 1);
        let binary = dir.path().join("usr/lib/foo");
        let tag = ["--root", &root, "--no-llm"].map(String::from);
        assert_eq!(tag_main(&tag).unwrap(), 0);
        assert_eq!(std::fs::read(binary).unwrap(), b"ELF\0");
    }

    #[test]
    fn arguments_are_read_as_argparse_reads_them() {
        let read = |line: &str| {
            let args: Vec<_> = line.split('|').map(str::to_owned).collect();
            parse(&args, &[("--limit", true), ("--json", false)], true)
        };
        let args = read("my|app|--lim|-3|--json").unwrap();
        assert_eq!(args.words, ["my", "app"]);
        assert_eq!(
            (args.int("--limit"), args.has("--json")),
            (Ok(Some(-3)), true)
        );
        assert_eq!(read("--|--json").unwrap().words, ["--json"]);
        for (line, error) in [
            ("a|--json|b", "unrecognized arguments: b"),
            (
                "a|--limit|--json",
                "argument --limit: expected one argument",
            ),
            ("--json", "the following arguments are required: query"),
            (
                "a|--json=1",
                "argument --json: ignored explicit argument '1'",
            ),
        ] {
            assert_eq!(read(line).unwrap_err(), error);
        }
    }

    #[test]
    fn hits_are_printed_as_before() {
        let hit = r#"{"category":"gui","name":"Némo","score":0.98765,"description":"note"}"#;
        assert_eq!(
            hit_line(&Json::parse(hit).unwrap()),
            "  [gui           ] Némo                          score=0.988  note"
        );
        assert_eq!(url_quote("é&/x ?"), "%C3%A9%26/x%20%3F");
        assert_eq!(quoted("no'ne\n\u{1b}"), "\"no'ne\\n\\x1b\"");
        let value = Json::parse(r#"[null,true,{"a":"b"},2.5]"#).unwrap();
        assert_eq!(json_text(&value), "[None, True, {'a': 'b'}, 2.5]");
    }
}
