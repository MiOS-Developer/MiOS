// AI-hint: Gates that the daemon governor has no hole (ungated task, dead knob, drifted budget fallback) and that the first-boot model provisioner is whole (program, unit, preset, tmpfiles).
// AI-related: src/mios-rs/mios-runtime/src/port/mios_daemon.rs, src/mios-rs/mios-runtime/src/port/mios_models_firstboot.rs, usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, usr/share/mios/mios.toml, usr/lib/systemd/system-preset/90-mios.preset
use super::support::{self, Check, Ctx, Walk};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("daemon-governor", |ctx: &Ctx| {
        governor(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("firstboot-provisioners", |ctx: &Ctx| {
        provisioners(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const DAEMON: &str = "usr/libexec/mios/mios-daemon";
const DAEMON_SOURCE: &str = "src/mios-rs/mios-runtime/src/port/mios_daemon.rs";
const CHAT: &str = "usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py";
/// Tasks that start no autonomous work: one answers a person's requests, which must not be
/// throttled, and one only reads the journal; what it hands on is judged by a gated task.
const EXEMPT_TASKS: [&str; 2] = ["serve", "journal"];
/// Knobs agent-pipe consumes, which owns the budget plane.
const ELSEWHERE: [&str; 4] = [
    "conversation_token_ceil",
    "autonomous_token_ceil",
    "autonomous_max_inflight",
    "window_s",
];

const UNIT_NAME: &str = "mios-models-firstboot.service";
const FETCHER: &str = "usr/libexec/mios/mios-models-firstboot";
const FETCHER_SOURCE: &str = "src/mios-rs/mios-runtime/src/port/mios_models_firstboot.rs";
const UNIT_DIR: &str = "usr/lib/systemd/system";
const PRESET: &str = "usr/lib/systemd/system-preset/90-mios.preset";
const TMPFILES_DIR: &str = "usr/lib/tmpfiles.d";

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// Python's text mode: every line ending reads as `\n`.
fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn lossy(path: &Path) -> Result<String, String> {
    support::text_lossy(path)
        .map(|t| newlines(&t))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Rust source without its comments and its test module.
fn rust_code(text: &str) -> Result<String, String> {
    let tests = regex(r"(?m)^#\[cfg\(test\)\]\s*\n(?:pub(?:\([^)]*\))? )?mod \w+ \{")?;
    let end = tests.find(text).map_or(text.len(), |m| m.start());
    let comment = regex(r"(?m)(^|\s)//.*$")?;
    Ok(comment.replace_all(&text[..end], "$1").into_owned())
}

/// The code of the program that miosd runs under the name of `link`.
fn program(root: &Path, link: &str, source: &str) -> Result<String, String> {
    if !support::linked_to_program(root, &root.join(link)) {
        return Err(format!(
            "{link} is not a link to miosd under a name it answers to, so {source} does not say what it does"
        ));
    }
    let code = rust_code(&newlines(&support::text(&root.join(source))?))?;
    let name = link.rsplit('/').next().unwrap_or(link);
    if !code.contains(&format!("(\"{name}\", main)")) {
        return Err(format!("{source} no longer holds the program {name}"));
    }
    Ok(code)
}

/// The one place in `code` that matches; anything else means the source changed shape.
fn only<'a>(code: &'a str, pattern: &str, what: &str) -> Result<regex::Captures<'a>, String> {
    let pattern = regex(pattern)?;
    let mut found = pattern.captures_iter(code);
    match (found.next(), found.next()) {
        (Some(one), None) => Ok(one),
        (None, _) => Err(format!("{what} is not in the source in the known form")),
        _ => Err(format!("{what} is in the source more than once")),
    }
}

/// A whole function; `indent` is what stands before its `fn` and its closing brace.
fn function<'a>(code: &'a str, indent: &str, name: &str, file: &str) -> Result<&'a str, String> {
    let pattern = format!(r"(?ms)^{indent}(?:pub )?fn {name}[<(].*?^{indent}\}}$");
    let found = only(code, &pattern, &format!("{file}: fn {name}"))?;
    Ok(found.get(0).map_or("", |m| m.as_str()))
}

/// A table's plain values; without any there is nothing to check, which is not a pass.
fn knobs<'a>(ssot: &'a Value, name: &str) -> Result<Vec<(&'a String, &'a Value)>, String> {
    let table = ssot.get(name).and_then(Value::as_table);
    let values = table.into_iter().flatten().filter(|(_, v)| !v.is_table());
    match values.collect::<Vec<_>>() {
        none if none.is_empty() => Err(format!("{}: [{name}] declares no knob", support::SSOT)),
        found => Ok(found),
    }
}

/// Code that may consume a knob. A name in a test or a comment is not a consumer.
fn consumer_sources(root: &Path) -> Result<Vec<String>, String> {
    let mut sources = Vec::new();
    for base in [
        "usr/libexec/mios",
        "usr/lib/mios",
        "src/mios-rs/mios-runtime/src",
    ] {
        for path in support::walk(&root.join(base), Walk::default()) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let rust = name.ends_with(".rs");
            if name.starts_with("test_")
                || !(rust || name.ends_with(".py") || name.starts_with("mios-"))
            {
                continue;
            }
            // The source of a tool that links to miosd is in the last base. The built program
            // holds every tool's text, its tests' and the SSOT's too, so it consumes nothing.
            if std::fs::read_link(&path).is_ok_and(|to| to.ends_with("bin/miosd")) {
                continue;
            }
            let Ok(text) = lossy(&path) else { continue };
            sources.push(if rust {
                rust_code(&text)?
            } else {
                let code = text.lines().filter(|l| !l.trim_start().starts_with('#'));
                code.collect::<Vec<_>>().join("\n")
            });
        }
    }
    Ok(sources)
}

fn drifted_fallbacks(root: &Path, budget: &[(&String, &Value)]) -> Result<Vec<String>, String> {
    let text = support::text(&root.join(CHAT))?;
    // What Python's int() accepts: single underscores between digits.
    let digits = regex(r"^[+-]?[0-9]+(_[0-9]+)*$")?;
    let mut drifted = Vec::new();
    for (key, want) in budget {
        let fallback = regex(&format!(r#""{}",\s*([0-9_]+)"#, regex::escape(key)))?;
        let Some(found) = fallback.captures(&text) else {
            drifted.push(format!("{key}: no number for it in {CHAT}"));
            continue;
        };
        let number = match want {
            Value::Integer(i) => Some(*i),
            Value::Float(f) => f.is_finite().then_some(*f as i64),
            Value::Boolean(b) => Some(i64::from(*b)),
            Value::String(s) if digits.is_match(s.trim()) => s.trim().replace('_', "").parse().ok(),
            _ => None,
        };
        let number = number.ok_or_else(|| format!("[budget].{key} is not a number"))?;
        if found[1].replace('_', "").parse() != Ok(number) {
            let want = want
                .as_str()
                .map_or_else(|| support::repr(want), str::to_owned);
            drifted.push(format!("{key}: fallback {} != SSOT {want}", &found[1]));
        }
    }
    Ok(drifted)
}

/// The names in the daemon's task table, the only thing its main loop starts work from.
fn tasks(code: &str) -> Result<Vec<&str>, String> {
    let table = only(
        code,
        r"(?s)const TASKS: \[Entry; (\d+)\] = \[\n(.*?)\n\];",
        &format!("{DAEMON_SOURCE}: the TASKS table"),
    )?;
    let entry = regex(r"\(\s*Daemon::(\w+),")?;
    let (_, [count, body]) = table.extract();
    let names: Vec<&str> = entry
        .captures_iter(body)
        .map(|c| c.extract::<1>().1[0])
        .collect();
    if count.parse() != Ok(names.len()) {
        return Err(format!(
            "{DAEMON_SOURCE}: TASKS declares {count} entries, of which {} are readable",
            names.len()
        ));
    }
    Ok(names)
}

fn governor(root: &Path) -> Result<Check, String> {
    let code = program(root, DAEMON, DAEMON_SOURCE)?;
    let ssot = support::ssot(root)?;
    let daemon = knobs(&ssot, "daemon")?;
    let budget = knobs(&ssot, "budget")?;

    let starter = function(&code, "", "start_due", DAEMON_SOURCE)?;
    if !starter.contains("TASKS[task].0(") {
        return Err(format!(
            "{DAEMON_SOURCE}: start_due does not start the tasks of TASKS"
        ));
    }
    // Deferring is the point: a call whose answer is not acted on gates nothing.
    let gate =
        regex(r#"\bif (?:[^{;]*\|\|\s+)?self\.pressed\("\w+"\) \{\s*(?:return|continue)\b"#)?;
    let mut rest = code.replacen(starter, "", 1);
    let (mut gated, mut bad) = (0, Vec::new());
    for name in tasks(&code)? {
        let body = function(&code, "    ", name, DAEMON_SOURCE)?;
        if EXEMPT_TASKS.contains(&name) {
            // The endpoint answers each request on a thread of its own.
            rest = rest.replacen(body, "", 1);
        } else if gate.is_match(body) {
            gated += 1;
        } else {
            bad.push(format!(
                "autonomous loop without the host-pressure gate: {name}"
            ));
        }
    }
    let thread = regex(r"\bthread::(?:spawn|scope|Builder)\b|\bscope\.spawn\(")?;
    for line in rest.lines().filter(|l| thread.is_match(l)) {
        bad.push(format!(
            "thread started outside the TASKS table, where nothing asks for the host-pressure gate: {}",
            line.trim()
        ));
    }

    let sources = consumer_sources(root)?;
    for (key, _) in &daemon {
        let quoted = [format!("\"{key}\""), format!("'{key}'")];
        let consumed = sources.iter().any(|s| quoted.iter().any(|q| s.contains(q)));
        if !ELSEWHERE.contains(&key.as_str()) && !consumed {
            bad.push(format!(
                "SSOT knob declared but never consumed: [daemon].{key}"
            ));
        }
    }
    bad.extend(
        drifted_fallbacks(root, &budget)?
            .iter()
            .map(|d| format!("agent-pipe budget fallback drifted from the SSOT -- {d}")),
    );
    Ok(Check::of(
        bad,
        format!(
            "daemon governor complete ({gated} autonomous loops gated, {} [daemon] + {} [budget] knobs consumed)",
            daemon.len(),
            budget.len()
        ),
    ))
}

/// Every path declared by a directory or file line of tmpfiles.d.
fn tmpfiles_paths(root: &Path) -> Result<BTreeSet<String>, String> {
    let dir = root.join(TMPFILES_DIR);
    let mut declared = BTreeSet::new();
    if !dir.is_dir() {
        return Ok(declared);
    }
    let unreadable = |e: std::io::Error| format!("{}: {e}", dir.display());
    for entry in std::fs::read_dir(&dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if !entry.file_name().to_string_lossy().ends_with(".conf") {
            continue;
        }
        for line in lossy(&entry.path())?.lines() {
            let mut fields = line.split_whitespace();
            if let (Some("d" | "D" | "v" | "f" | "F"), Some(path)) = (fields.next(), fields.next())
            {
                declared.insert(path.to_owned());
            }
        }
    }
    Ok(declared)
}

/// The first `key=` of a unit file; empty when absent.
fn unit_field(text: &str, key: &str) -> Result<String, String> {
    let found = regex(&format!(r"(?m)^{key}\s*=[ \t]*(.*)$"))?.captures(text);
    Ok(found.map_or_else(String::new, |c| c[1].trim().to_owned()))
}

/// The completion marker the provisioner writes and the /var directories it fills.
fn provisioner_paths(code: &str) -> Result<(String, [String; 2]), String> {
    let first = |pattern: &str, what: &str| {
        let what = format!("{FETCHER_SOURCE}: {what}");
        only(code, pattern, &what).map(|c| c.get(1).map_or("", |m| m.as_str()).to_owned())
    };
    let default = r#"\s*\.unwrap_or_else\(\|\| "([^"]+)"\.into\(\)\)"#;
    let state = first(
        &format!(r#"\blet state = set\("MIOS_MODELS_STATE_DIR"\){default}"#),
        "the default state directory",
    )?;
    let models = first(
        &format!(r#"\bmodels: set\("MIOS_MODELS_DIR"\){default}"#),
        "the default model directory",
    )?;
    let marker = first(
        r#"\bsentinel: state\.join\("([^"]+)"\)"#,
        "the sentinel's name",
    )?;
    first(
        r"(\btouch\(&paths\.sentinel\))",
        "the line that writes the sentinel",
    )?;
    Ok((format!("{state}/{marker}"), [state, models]))
}

fn provisioners(root: &Path) -> Result<Check, String> {
    let one = |finding: String| Ok(Check::of(vec![finding], ""));
    if root.join(FETCHER).symlink_metadata().is_err() {
        return one(format!("{UNIT_NAME}: fetcher {FETCHER} does not exist"));
    }
    let unit_path = root.join(UNIT_DIR).join(UNIT_NAME);
    if !unit_path.is_file() {
        return one(format!("{UNIT_NAME}: unit file missing from {UNIT_DIR}/"));
    }
    let (written, var_dirs) = provisioner_paths(&program(root, FETCHER, FETCHER_SOURCE)?)?;
    let unit = lossy(&unit_path)?;
    let mut bad = Vec::new();

    let exec = unit_field(&unit, "ExecStart")?;
    let runs =
        |word: &str| word.trim_start_matches(['-', '+', '@', '!', ':']) == format!("/{FETCHER}");
    if !exec.split_whitespace().any(runs) {
        bad.push(format!(
            "{UNIT_NAME}: ExecStart does not run {FETCHER} (got {})",
            support::repr_str(&exec)
        ));
    }

    let condition = unit_field(&unit, "ConditionPathExists")?;
    match condition.strip_prefix('!').map(str::trim) {
        None => bad.push(format!(
            "{UNIT_NAME}: no ConditionPathExists=!<sentinel> gate (got {}) -- the oneshot would re-run every boot",
            support::repr_str(&condition)
        )),
        Some(sentinel) if sentinel != written => bad.push(format!(
            "{UNIT_NAME}: gates on {sentinel} but the fetcher writes {written} -- the sentinel is never written, so the unit runs forever"
        )),
        Some(_) => {}
    }

    let preset = root.join(PRESET);
    let enabled = format!(r"(?m)^enable\s+{}\s*$", regex::escape(UNIT_NAME));
    if !preset.is_file() {
        bad.push(format!("{PRESET} is missing"));
    } else if !regex(&enabled)?.is_match(&lossy(&preset)?) {
        bad.push(format!(
            "{UNIT_NAME}: not enabled in {PRESET} -- installed but never started"
        ));
    }

    let declared = tmpfiles_paths(root)?;
    for dir in var_dirs.iter().filter(|d| !declared.contains(*d)) {
        bad.push(format!(
            "{UNIT_NAME}: writes {dir}, which no tmpfiles.d file declares (Architectural Law 2: no mkdir in /var)"
        ));
    }
    Ok(Check::of(
        bad,
        "the first-boot model provisioner is whole (fetcher+unit+preset+tmpfiles)",
    ))
}

#[cfg(test)]
mod tests {
    use super::super::runtime_units::tests::{judge, plant};
    use super::*;

    /// File, text to replace (all of the file when empty), new text (empty with an empty old
    /// text: the file goes).
    type Change<'a> = (&'a str, &'a str, &'a str);

    /// Runs `check` on the tree of `files` and links to miosd, once for each row's changes.
    fn run(
        check: fn(&Path) -> Result<Check, String>,
        files: &[(&str, &str)],
        links: &[&str],
        rows: &[(&str, &[Change], &str)],
    ) {
        judge(rows.iter().map(|(case, changes, want)| {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            for (rel, body) in files {
                plant(root, rel, body);
            }
            for link in links {
                plant(root, link, "-> ../../bin/miosd");
            }
            for (rel, old, new) in *changes {
                if old.is_empty() && new.is_empty() {
                    std::fs::remove_file(root.join(rel)).unwrap();
                } else if old.is_empty() {
                    plant(root, rel, new);
                } else {
                    let body = std::fs::read_to_string(root.join(rel)).unwrap();
                    assert!(body.contains(old), "{case}: {rel} has no {old:?} to change");
                    plant(root, rel, &body.replace(old, new));
                }
            }
            let got = check(root).unwrap_or_else(Check::cannot_run);
            (*case, root.to_owned(), got, *want)
        }));
    }

    const DAEMON_CODE: &str = r#"pub const TOOLS: &[crate::Tool] = &[("mios-daemon", main)];
const TASKS: [Entry; 3] = [
    (Daemon::worker, |_| None),
    (Daemon::serve, |_| Some(0.0)),
    (Daemon::watch, |_| Some(1.0)),
];
impl Daemon {
    fn worker(&self) -> Option<Duration> {
        if self.idle() || self.pressed("worker") {
            return None;
        }
        knob("knob_a", 1.0);
        None
    }

    fn serve(&self) -> Option<Duration> {
        std::thread::scope(|scope| scope.spawn(|| {}));
        None
    }

    /// Reads its queue under pressure too.
    fn watch(&self) -> Option<Duration> {
        loop {
            if self.pressed("watch") {
                continue;
            }
        }
    }
}

fn start_due(daemon: &Arc<Daemon>) {
    std::thread::Builder::new().spawn(move || {
        TASKS[task].0(&worker);
    });
}

#[cfg(test)]
mod tests {
    // Neither the thread nor the knob here belongs to the daemon.
    fn t() {
        std::thread::spawn(|| knob("knob_t"));
    }
}
"#;
    const KNOBS: &str = "[daemon]\nknob_a = 1\n[daemon.sub]\nx = 1\n[budget]\nautonomous_max_inflight = 1000\n[budget.sub]\nx = 1\n";
    const KNOB: &str = "knob(\"knob_a\", 1.0);";
    const DEAD: &str = "SSOT knob declared but never consumed: [daemon].knob_a";
    const UNGATED: &str = "autonomous loop without the host-pressure gate: worker";
    const GATE: &str =
        "if self.idle() || self.pressed(\"worker\") {\n            return None;\n        }";

    #[test]
    fn a_hole_in_the_daemon_governor_is_found() {
        let source = DAEMON_SOURCE;
        let clean = "clean: daemon governor complete (2 autonomous loops gated, 1 [daemon] + 1 [budget] knobs consumed)";
        let rows: &[(&str, &[Change], &str)] = &[
            ("complete; the endpoint needs no gate", &[], clean),
            (
                "a task without the gate",
                &[
                    (source, "[Entry; 3] = [", "[Entry; 4] = [\n    (Daemon::rogue, |_| Some(0.0)),"),
                    (source, "impl Daemon {", "impl Daemon {\n    fn rogue(&self) -> Option<Duration> {\n        None\n    }\n"),
                ],
                "autonomous loop without the host-pressure gate: rogue",
            ),
            ("the gate gone", &[(source, GATE, "")], UNGATED),
            ("the gate's answer ignored", &[(source, GATE, "self.pressed(\"worker\");")], UNGATED),
            ("the gate turned round", &[(source, "|| self.pressed(\"worker\")", "|| !self.pressed(\"worker\")")], UNGATED),
            ("the gate in a comment", &[(source, GATE, "// if self.pressed(\"worker\") { return None; }")], UNGATED),
            (
                "work started beside the table",
                &[(source, "fn start_due(", "fn rogue() {\n    std::thread::spawn(|| {});\n}\n\nfn start_due(")],
                "thread started outside the TASKS table, where nothing asks for the host-pressure gate: std::thread::spawn(|| {});",
            ),
            (
                "more threads inside a gated task",
                &[(source, KNOB, "knob(\"knob_a\", 1.0);\n        std::thread::scope(|s| s.run());\n        scope.spawn(|| {});")],
                "thread started outside the TASKS table, where nothing asks for the host-pressure gate: std::thread::scope(|s| s.run());\nthread started outside the TASKS table, where nothing asks for the host-pressure gate: scope.spawn(|| {});",
            ),
            ("a knob nothing reads", &[(source, KNOB, "")], DEAD),
            ("a knob only in the built miosd behind the link", &[(source, KNOB, ""), ("usr/bin/miosd", "", "\"knob_a\"")], DEAD),
            ("a knob agent-pipe owns", &[(source, KNOB, ""), (support::SSOT, "knob_a", "window_s")], clean),
            ("a knob in a comment", &[(source, KNOB, "// knob(\"knob_a\")")], DEAD),
            ("a knob after code, in a comment", &[(source, KNOB, "work(); // knob(\"knob_a\")")], DEAD),
            ("a knob in the program's tests", &[(source, KNOB, ""), (source, "knob_t", "knob_a")], DEAD),
            ("a knob in a Python comment", &[(source, KNOB, ""), ("usr/lib/mios/x.py", "", "  # \"knob_a\"\n")], DEAD),
            ("a knob in a Python test", &[(source, KNOB, ""), ("usr/libexec/mios/test_mios_thing.py", "", "X = \"knob_a\"\n")], DEAD),
            ("a knob in a file that is no program", &[(source, KNOB, ""), ("usr/lib/mios/x.md", "", "\"knob_a\"\n")], DEAD),
            ("a knob another script reads", &[(source, KNOB, ""), ("usr/libexec/mios/mios-x", "", "get('knob_a')\n")], clean),
            ("a knob another program reads", &[(source, KNOB, ""), ("src/mios-rs/mios-runtime/src/x.rs", "", "get(\"knob_a\")\n")], clean),
            (
                "a drifted fallback",
                &[(CHAT, "1_000", "9")],
                "agent-pipe budget fallback drifted from the SSOT -- autonomous_max_inflight: fallback 9 != SSOT 1000",
            ),
            (
                "a budget knob agent-pipe does not read",
                &[(CHAT, "autonomous_max_inflight", "other")],
                "agent-pipe budget fallback drifted from the SSOT -- autonomous_max_inflight: no number for it in usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py",
            ),
            (
                "every hole at once",
                &[(source, GATE, ""), (source, KNOB, ""), (CHAT, "1_000", "9")],
                "autonomous loop without the host-pressure gate: worker\nSSOT knob declared but never consumed: [daemon].knob_a\nagent-pipe budget fallback drifted from the SSOT -- autonomous_max_inflight: fallback 9 != SSOT 1000",
            ),
            ("a fractional ceiling", &[(support::SSOT, "1000", "1000.7")], clean),
            ("a ceiling written as text", &[(support::SSOT, "1000", "\" 1_000 \"")], clean),
            (
                "a fractional ceiling that drifted",
                &[(support::SSOT, "1000", "1000.7"), (CHAT, "1_000", "7")],
                "agent-pipe budget fallback drifted from the SSOT -- autonomous_max_inflight: fallback 7 != SSOT 1000.7",
            ),
            (
                "a ceiling written as text that drifted",
                &[(support::SSOT, "1000", "\" 1_000 \""), (CHAT, "1_000", "7")],
                "agent-pipe budget fallback drifted from the SSOT -- autonomous_max_inflight: fallback 7 != SSOT  1_000 ",
            ),
            ("a ceiling that is nan", &[(support::SSOT, "1000", "nan")], "cannot run: [budget].autonomous_max_inflight is not a number"),
            ("a ceiling that is inf", &[(support::SSOT, "1000", "inf")], "cannot run: [budget].autonomous_max_inflight is not a number"),
            ("a ceiling with a double underscore", &[(support::SSOT, "1000", "\"1__0\"")], "cannot run: [budget].autonomous_max_inflight is not a number"),
            ("a ceiling that is a word", &[(support::SSOT, "1000", "\"x\"")], "cannot run: [budget].autonomous_max_inflight is not a number"),
            ("a ceiling that is a list", &[(support::SSOT, "1000", "[1]")], "cannot run: [budget].autonomous_max_inflight is not a number"),
            ("no daemon knob", &[(support::SSOT, "knob_a = 1\n", "")], "cannot run: usr/share/mios/mios.toml: [daemon] declares no knob"),
            ("no budget table", &[(support::SSOT, "budget", "other")], "cannot run: usr/share/mios/mios.toml: [budget] declares no knob"),
            ("no SSOT", &[(support::SSOT, "", "")], "cannot run: ROOT/usr/share/mios/mios.toml: *"),
            ("no agent-pipe source", &[(CHAT, "", "")], "cannot run: ROOT/usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py: *"),
            ("no daemon source", &[(source, "", "")], "cannot run: usr/libexec/mios/mios-daemon is not a link to miosd *"),
            ("the daemon link gone", &[(DAEMON, "", "")], "cannot run: usr/libexec/mios/mios-daemon is not a link to miosd *"),
            ("the daemon is a script again", &[(DAEMON, "", "def rogue_loop():\n    pass\n")], "cannot run: usr/libexec/mios/mios-daemon is not a link to miosd *"),
            (
                "the daemon in another file",
                &[(source, "\"mios-daemon\"", "\"other\""), ("src/mios-rs/mios-runtime/src/port/new.rs", "", "(\"mios-daemon\", main)\n")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_daemon.rs no longer holds the program mios-daemon",
            ),
            (
                "the task table under another name",
                &[(source, "const TASKS", "const WORK")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_daemon.rs: the TASKS table is not in the source in the known form",
            ),
            (
                "a task that is no method",
                &[(source, "(Daemon::worker,", "(worker,")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_daemon.rs: TASKS declares 3 entries, of which 2 are readable",
            ),
            (
                "a task whose body is not found",
                &[(source, "fn worker(", "fn labourer(")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_daemon.rs: fn worker is not in the source in the known form",
            ),
            (
                "a task with two bodies",
                &[(source, "fn watch(", "fn worker(")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_daemon.rs: fn worker is in the source more than once",
            ),
            (
                "a loop that runs something else than the table",
                &[(source, "TASKS[task].0(", "OTHER[task].0(")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_daemon.rs: start_due does not start the tasks of TASKS",
            ),
        ];
        let chat = "f(\"MIOS_BUDGET\", \"autonomous_max_inflight\", 1_000)\n";
        let files = [(source, DAEMON_CODE), (support::SSOT, KNOBS), (CHAT, chat)];
        run(governor, &files, &[DAEMON], rows);
    }

    const FETCHER_CODE: &str = r#"pub const TOOLS: &[crate::Tool] = &[("mios-models-firstboot", main)];
fn main(_: &[String]) -> i32 {
    let state = set("MIOS_MODELS_STATE_DIR").unwrap_or_else(|| "/var/lib/mios".into());
    let paths = Paths {
        models: set("MIOS_MODELS_DIR")
            .unwrap_or_else(|| "/var/lib/mios/models".into())
            .into(),
        sentinel: state.join(".done"),
    };
    touch(&paths.sentinel);
}
"#;
    const UNIT: &str = "usr/lib/systemd/system/mios-models-firstboot.service";
    const TMPFILES: &str = "usr/lib/tmpfiles.d/m.conf";

    #[test]
    fn a_gap_in_the_first_boot_provisioner_is_found() {
        let source = FETCHER_SOURCE;
        let clean =
            "clean: the first-boot model provisioner is whole (fetcher+unit+preset+tmpfiles)";
        let not_enabled = "mios-models-firstboot.service: not enabled in usr/lib/systemd/system-preset/90-mios.preset -- installed but never started";
        let undeclared = "mios-models-firstboot.service: writes /var/lib/mios/models, which no tmpfiles.d file declares (Architectural Law 2: no mkdir in /var)";
        let rows: &[(&str, &[Change], &str)] = &[
            ("whole", &[], clean),
            ("an ExecStart with a prefix and options", &[(UNIT, "=/usr/libexec/mios/mios-models-firstboot", "=-/usr/libexec/mios/mios-models-firstboot --x")], clean),
            ("CRLF line ends", &[(UNIT, "\n", "\r\n"), (PRESET, "\n", "\r\n")], clean),
            (
                "no fetcher",
                &[(FETCHER, "", "")],
                "mios-models-firstboot.service: fetcher usr/libexec/mios/mios-models-firstboot does not exist",
            ),
            (
                "no unit",
                &[(UNIT, "", "")],
                "mios-models-firstboot.service: unit file missing from usr/lib/systemd/system/",
            ),
            (
                "an ExecStart that runs something else",
                &[(UNIT, "/usr/libexec/mios/mios-models-firstboot", "/usr/bin/true")],
                "mios-models-firstboot.service: ExecStart does not run usr/libexec/mios/mios-models-firstboot (got '/usr/bin/true')",
            ),
            (
                "an ExecStart that only resembles the fetcher",
                &[(UNIT, "mios-models-firstboot\n", "mios-models-firstboot.bak\n")],
                "mios-models-firstboot.service: ExecStart does not run usr/libexec/mios/mios-models-firstboot (got '/usr/libexec/mios/mios-models-firstboot.bak')",
            ),
            (
                "no condition",
                &[(UNIT, "ConditionPathExists=!/var/lib/mios/.done\n", "")],
                "mios-models-firstboot.service: no ConditionPathExists=!<sentinel> gate (got '') -- the oneshot would re-run every boot",
            ),
            (
                "a condition the wrong way round",
                &[(UNIT, "=!/var", "=/var")],
                "mios-models-firstboot.service: no ConditionPathExists=!<sentinel> gate (got '/var/lib/mios/.done') -- the oneshot would re-run every boot",
            ),
            (
                "a condition on another path",
                &[(UNIT, "/.done", "/.other")],
                "mios-models-firstboot.service: gates on /var/lib/mios/.other but the fetcher writes /var/lib/mios/.done -- the sentinel is never written, so the unit runs forever",
            ),
            (
                "a sentinel the program renamed",
                &[(source, ".done", ".done-v2")],
                "mios-models-firstboot.service: gates on /var/lib/mios/.done but the fetcher writes /var/lib/mios/.done-v2 -- the sentinel is never written, so the unit runs forever",
            ),
            ("no preset file", &[(PRESET, "", "")], "usr/lib/systemd/system-preset/90-mios.preset is missing"),
            ("another unit enabled", &[(PRESET, "mios-models-firstboot", "something-else")], not_enabled),
            ("a longer unit name enabled", &[(PRESET, ".service", ".service.bak")], not_enabled),
            ("a directory only in a comment", &[(TMPFILES, "d /var/lib/mios/models", "# d /var/lib/mios/models")], undeclared),
            (
                "a model directory the program moved",
                &[(source, "/var/lib/mios/models", "/var/lib/new")],
                "mios-models-firstboot.service: writes /var/lib/new, which no tmpfiles.d file declares (Architectural Law 2: no mkdir in /var)",
            ),
            (
                "no tmpfiles",
                &[(TMPFILES, "", "")],
                "mios-models-firstboot.service: writes /var/lib/mios, which no tmpfiles.d file declares (Architectural Law 2: no mkdir in /var)\nmios-models-firstboot.service: writes /var/lib/mios/models, which no tmpfiles.d file declares (Architectural Law 2: no mkdir in /var)",
            ),
            (
                "an empty unit, no preset file",
                &[(UNIT, "", "\n"), (PRESET, "", "")],
                "mios-models-firstboot.service: ExecStart does not run usr/libexec/mios/mios-models-firstboot (got '')\nmios-models-firstboot.service: no ConditionPathExists=!<sentinel> gate (got '') -- the oneshot would re-run every boot\nusr/lib/systemd/system-preset/90-mios.preset is missing",
            ),
            (
                "the fetcher is a script again",
                &[(FETCHER, "", "SENTINEL = \"/var/lib/mios/.done\"\n")],
                "cannot run: usr/libexec/mios/mios-models-firstboot is not a link to miosd *",
            ),
            ("no source", &[(source, "", "")], "cannot run: usr/libexec/mios/mios-models-firstboot is not a link to miosd *"),
            (
                "a sentinel that is never written",
                &[(source, "touch(&paths.sentinel)", "drop(&paths.sentinel)")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_models_firstboot.rs: the line that writes the sentinel is not in the source in the known form",
            ),
            (
                "a sentinel path built another way",
                &[(source, "state.join(", "other(")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_models_firstboot.rs: the sentinel's name is not in the source in the known form",
            ),
            (
                "a state directory found another way",
                &[(source, "MIOS_MODELS_STATE_DIR", "OTHER")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_models_firstboot.rs: the default state directory is not in the source in the known form",
            ),
            (
                "a model directory found another way",
                &[(source, "MIOS_MODELS_DIR", "OTHER")],
                "cannot run: src/mios-rs/mios-runtime/src/port/mios_models_firstboot.rs: the default model directory is not in the source in the known form",
            ),
        ];
        let files = [
            (source, FETCHER_CODE),
            (UNIT, "[Unit]\nConditionPathExists=!/var/lib/mios/.done\n[Service]\nExecStart=/usr/libexec/mios/mios-models-firstboot\n"),
            (PRESET, "enable mios-models-firstboot.service\n"),
            (TMPFILES, "d /var/lib/mios 0755 root root -\nd /var/lib/mios/models 0750 827 827 -\n"),
        ];
        run(provisioners, &files, &[FETCHER], rows);
    }
}
