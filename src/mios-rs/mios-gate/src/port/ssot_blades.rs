// AI-hint: Blade coverage: every container and long-running unit is capability-gated, seat-side or registered ungated, and nothing starts, or serves only, a unit gated off.
use super::support::{present, repr, ssot, Check, Ctx, SSOT};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[("blade-coverage", blade_coverage)];
pub const TOOLS: &[super::Tool] = &[];

const UNIT_DIR: &str = "usr/lib/systemd/system";
const QUADLET_DIR: &str = "usr/share/containers/systemd";
/// After= is absent on purpose: ordering activates nothing, so it never propagates a gate.
const PULL_KEYS: [&str; 4] = ["Requires=", "BindsTo=", "Requisite=", "Wants="];
/// What Python's `str.splitlines()` splits on.
const LINE_ENDS: [char; 10] = [
    '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
];

type Set = BTreeSet<String>;
type Caps = BTreeMap<String, Vec<String>>;

fn blade_coverage(ctx: &Ctx) -> Check {
    let result = ssot(&ctx.root).and_then(|data| match &data {
        Value::Table(table) => coverage(table, &ctx.root),
        _ => Err(format!("{SSOT} is not a table")),
    });
    result.unwrap_or_else(Check::cannot_run)
}

/// Python truthiness: an empty or zero value reads as undeclared.
fn declared<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
    table.get(key).filter(|v| match v {
        Value::String(s) => !s.is_empty(),
        Value::Integer(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::Boolean(b) => *b,
        Value::Datetime(_) => true,
        Value::Array(a) => !a.is_empty(),
        Value::Table(t) => !t.is_empty(),
    })
}

/// The table under `key`, empty when undeclared; another type is an error, not an empty subject.
fn table(parent: &Table, key: &str) -> Result<Table, String> {
    match declared(parent, key) {
        None => Ok(Table::new()),
        Some(Value::Table(t)) => Ok(t.clone()),
        Some(other) => Err(format!(
            "{SSOT}: {key} must be a table, got {}",
            repr(other)
        )),
    }
}

fn plain(value: &Value) -> String {
    value.as_str().map_or_else(|| repr(value), str::to_owned)
}

/// The names an array lists or a table keys, empty when undeclared.
fn names(parent: &Table, key: &str) -> Result<Vec<String>, String> {
    match declared(parent, key) {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => Ok(a.iter().map(plain).collect()),
        Some(Value::Table(t)) => Ok(t.keys().cloned().collect()),
        Some(other) => Err(format!("{SSOT}: {key} must be a list, got {}", repr(other))),
    }
}

fn trimmed(names: Vec<String>) -> Vec<String> {
    let names = names.iter().map(|n| n.trim());
    names.filter(|n| !n.is_empty()).map(str::to_owned).collect()
}

/// `{name: [capability, ...]}` of a [blade] sub-table; a bare string is a list of one.
fn caps(blade: &Table, key: &str) -> Result<Caps, String> {
    let entries = table(blade, key)?;
    let read = |name: &String| {
        let list = match declared(&entries, name) {
            Some(Value::String(one)) => vec![one.clone()],
            _ => names(&entries, name)?,
        };
        Ok((name.clone(), trimmed(list)))
    };
    entries.keys().map(read).collect()
}

/// One entry of a unit directory.
struct Unit {
    file: String,
    stem: String,
    body: String,
    /// False for a unit masked by a link to /dev/null, which reads as empty.
    is_file: bool,
}

impl Unit {
    fn lines(&self) -> impl Iterator<Item = &str> {
        self.body.split(LINE_ENDS)
    }
}

/// The entries of `root`/`rel` with a suffix, by file name. Directories and dangling links are
/// passed over; a file that cannot be read, or a tracked directory that is gone, is an error.
fn units_in(root: &Path, rel: &str) -> Result<Vec<Unit>, String> {
    let dir = &root.join(rel);
    if !present(root, dir)? {
        return Ok(Vec::new());
    }
    let failed = |path: &Path, e| format!("cannot read {}: {e}", path.display());
    let mut units = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| failed(dir, e))? {
        let entry = entry.map_err(|e| failed(dir, e))?;
        let (path, file) = (entry.path(), entry.file_name());
        let file = file.to_string_lossy().into_owned();
        let Some((stem, _)) = file.rsplit_once('.') else {
            continue;
        };
        if path.is_dir() || !path.exists() {
            continue;
        }
        let body = std::fs::read(&path).map_err(|e| failed(&path, e))?;
        units.push(Unit {
            stem: stem.to_owned(),
            body: String::from_utf8_lossy(&body).into_owned(),
            is_file: path.is_file(),
            file,
        });
    }
    units.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(units)
}

/// Shipped services that stay up. A oneshot runs and exits, so it needs no gate.
fn long_running(data: &Table, units: &[Unit]) -> Result<Set, String> {
    let mut out = Set::new();
    for unit in units {
        if !unit.file.ends_with(".service") || unit.file.contains('@') {
            continue;
        }
        let declared_type = unit.lines().find_map(|l| l.strip_prefix("Type="));
        let mut kind = declared_type.unwrap_or_default().trim().to_owned();
        if kind == "@base" {
            // A generated unit's placeholder; mios-unit-gen takes the value from the base.
            let extends = table(&table(data, "units")?, &unit.file)?;
            let base = extends.get("extends").and_then(Value::as_str);
            let base = table(&table(data, "unit_bases")?, base.unwrap_or_default())?;
            let service = table(&base, "Service")?;
            kind = declared(&service, "Type").map(plain).unwrap_or_default();
        }
        if kind != "oneshot" {
            out.insert(unit.stem.clone());
        }
    }
    Ok(out)
}

/// `{unit: units it activates}`. Of two files with one stem, the later one that pulls anything
/// stands for both.
fn unit_pulls(units: &[Unit]) -> BTreeMap<&str, Set> {
    let mut out = BTreeMap::new();
    for unit in units.iter().filter(|u| u.is_file) {
        let pulled = unit
            .lines()
            .filter_map(|l| PULL_KEYS.iter().find_map(|k| l.strip_prefix(k)));
        let deps: Set = pulled
            .flat_map(str::split_whitespace)
            .map(|d| d.strip_suffix(".service").unwrap_or(d).to_owned())
            .collect();
        if !deps.is_empty() {
            out.insert(unit.stem.as_str(), deps);
        }
    }
    out
}

/// `{port key: units naming it}`, by MIOS_PORT_<KEY> or by its number, outside comments.
fn port_namers(data: &Table, units: &[Unit]) -> Result<BTreeMap<String, Set>, String> {
    let code: Vec<(&str, String)> = units
        .iter()
        .filter(|u| u.is_file)
        .map(|u| {
            let lines = u.lines().filter(|l| !l.trim_start().starts_with('#'));
            (u.stem.as_str(), lines.collect::<Vec<_>>().join("\n"))
        })
        .collect();
    let mut out = BTreeMap::new();
    for (key, value) in table(data, "ports")? {
        let Some(number) = value.as_integer().or(value.as_bool().map(i64::from)) else {
            continue;
        };
        let name = regex::escape(&key.to_uppercase());
        let named = Regex::new(&format!(
            r"\bMIOS_PORTS?_{name}\b|(?:^|[^0-9]){number}(?:[^0-9]|$)"
        ))
        .map_err(|e| e.to_string())?;
        let namers = code.iter().filter(|(_, body)| named.is_match(body));
        out.insert(key, namers.map(|(stem, _)| (*stem).to_owned()).collect());
    }
    Ok(out)
}

/// Ports whose client is the human: those a [urls] entry or [ai].endpoint resolves.
fn person_facing(data: &Table) -> Result<Set, String> {
    let port = Regex::new(r"\$\{MIOS_PORTS?_([A-Z0-9_]+)\}").map_err(|e| e.to_string())?;
    let (urls, ai) = (table(data, "urls")?, table(data, "ai")?);
    let urls = urls.values().filter_map(Value::as_str).map(str::to_owned);
    let texts: Vec<_> = urls.chain(ai.get("endpoint").map(plain)).collect();
    Ok(texts
        .iter()
        .flat_map(|text| port.captures_iter(text))
        .map(|m| m[1].to_lowercase())
        .collect())
}

fn join(set: impl IntoIterator<Item = String>, separator: &str) -> String {
    set.into_iter().collect::<Vec<_>>().join(separator)
}

fn coverage(data: &Table, root: &Path) -> Result<Check, String> {
    let units = units_in(root, UNIT_DIR)?;
    let containers: Set = names(data, "containers")?.into_iter().collect();
    let must = &containers | &long_running(data, &units)?;
    if must.is_empty() {
        let vacuous = "no containers and no long-running units found -- the gate would pass vacuously over an empty set";
        return Ok(Check::of(vec![vacuous.to_owned()], ""));
    }
    let shipped = units.iter().filter(|u| u.is_file).map(|u| u.stem.clone());
    let known = &containers | &shipped.collect();

    let blade = table(data, "blade")?;
    let requires = caps(&blade, "requires")?;
    let any_of = caps(&blade, "any_of")?;
    let list = |key| names(&blade, key).map(trimmed);
    let (ungated, seat_side) = (list("ungated")?, list("seat_side")?);
    let opt_in: Set = list("opt_in_caps")?.into_iter().collect();
    let soft_ok: Set = list("soft_ok")?.into_iter().collect();
    let archetype_caps: Set = caps(&blade, "archetypes")?
        .into_values()
        .flatten()
        .collect();
    // An opt-in capability is granted through FEATURES, not by an archetype.
    let granted = &archetype_caps | &opt_in;

    let required: Set = requires.keys().cloned().collect();
    let alternative: Set = any_of.keys().cloned().collect();
    let register: Set = ungated.iter().cloned().collect();
    let seat: Set = seat_side.iter().cloned().collect();
    let gated = &required | &alternative;
    let mut found = Vec::new();

    for (name, list, set) in [
        ("ungated", &ungated, &register),
        ("seat_side", &seat_side, &seat),
    ] {
        if list.len() != set.len() {
            let twice = set
                .iter()
                .filter(|u| list.iter().filter(|x| x == u).count() > 1);
            found.push(format!(
                "[blade].{name} lists a unit twice: {}",
                join(twice.cloned(), ", ")
            ));
        }
    }
    for (label, set) in [
        ("[blade.requires] gates", &required),
        ("[blade.any_of] gates", &alternative),
        ("[blade].ungated names", &register),
        ("[blade].seat_side names", &seat),
    ] {
        for unit in set - &known {
            found.push(format!(
                "{label} '{unit}', which is not a declared container or a shipped unit"
            ));
        }
    }
    let gated_twice = &(&required & &alternative) | &(&gated & &(&register | &seat));
    for unit in &gated_twice | &(&register & &seat) {
        found.push(format!(
            "unit '{unit}' is classified more than once -- gated, any-of, seat-side and ungated are mutually exclusive"
        ));
    }

    for (unit, caps) in &any_of {
        let distinct = caps.iter().collect::<BTreeSet<_>>().len();
        if distinct < 2 {
            found.push(format!(
                "[blade.any_of].{unit} lists {distinct} distinct capabilit{} -- an OR of fewer than two is a plain [blade.requires] entry",
                if distinct == 1 { "y" } else { "ies" }
            ));
        }
        for cap in caps.iter().filter(|c| !granted.contains(*c)) {
            found.push(format!(
                "capability '{cap}' (any-of for {unit}) is granted by NO archetype and is not in [blade].opt_in_caps -- nothing could ever activate it"
            ));
        }
    }
    let used: Set = requires
        .values()
        .chain(any_of.values())
        .flatten()
        .cloned()
        .collect();
    for cap in &opt_in - &used {
        found.push(format!(
            "[blade].opt_in_caps names '{cap}', which no unit in [blade.requires] or [blade.any_of] uses -- dead weight"
        ));
    }
    for cap in &opt_in & &archetype_caps {
        found.push(format!(
            "[blade].opt_in_caps names '{cap}', which an archetype already grants -- it is not an opt-in"
        ));
    }

    for (unit, caps) in &requires {
        if caps.is_empty() {
            found.push(format!(
                "[blade.requires].{unit} lists no capability -- an empty list gates nothing, so say so in [blade].seat_side instead"
            ));
        }
        if caps.iter().any(|c| c == "gpu-serving")
            && declared(&table(&blade, "cpu_fallbacks")?, unit).is_none()
        {
            found.push(format!(
                "unit '{unit}' requires 'gpu-serving' but declares no fallback in [blade.cpu_fallbacks] (task_2237)"
            ));
        }
        for cap in caps.iter().filter(|c| !granted.contains(*c)) {
            found.push(format!(
                "capability '{cap}' (required by {unit}) is granted by NO archetype -- nothing could ever activate it"
            ));
        }
    }
    for unit in &(&(&must - &gated) - &register) - &seat {
        found.push(format!(
            "unit '{unit}' is classified nowhere -- gate it in [blade.requires] or [blade.any_of], declare it in [blade].seat_side, or register the debt in [blade].ungated"
        ));
    }

    // An any-of unit counts under its archetype-granted alternatives only: the opt-in one is the
    // seat's exception, never a reason a dependent is wrong.
    let mut gates: BTreeMap<String, Set> = BTreeMap::new();
    for (unit, caps) in &requires {
        gates.insert(unit.clone(), caps.iter().cloned().collect());
    }
    for (unit, caps) in &any_of {
        gates.insert(unit.clone(), &caps.iter().cloned().collect() - &opt_in);
    }
    let excused = &seat | &soft_ok;
    for (unit, deps) in unit_pulls(&units) {
        let hit = &deps & &gated;
        let need: Set = hit.iter().flat_map(|d| gates[d].clone()).collect();
        let missing = &need - gates.get(unit).unwrap_or(&Set::new());
        if missing.is_empty() || excused.contains(unit) {
            continue;
        }
        found.push(format!(
            "unit '{unit}' activates {} but is missing their capability {} -- it would start where its dependency is condition-skipped",
            join(hit, "/"),
            join(missing, "/")
        ));
    }

    // A seat-side unit whose port only gated units dial. The coupling is an address, which the
    // dependency walk above cannot see.
    let mut namers = units;
    namers.extend(units_in(root, QUADLET_DIR)?);
    let human = person_facing(data)?;
    for (port, namers) in port_namers(data, &namers)? {
        let (binders, others) = (&namers & &seat, &namers - &seat);
        let ungated_client = !(&(&others - &gated) - &soft_ok).is_empty();
        if human.contains(&port) || binders.is_empty() || others.is_empty() || ungated_client {
            continue;
        }
        found.push(format!(
            "seat-side {} binds '{port}', but every other unit naming it ({}) is capability-gated -- on a seat it serves nothing",
            join(binders, "/"),
            join(others, ", ")
        ));
    }

    Ok(Check::of(
        found,
        format!(
            "{} unit(s) require a classification: {} gated, {} any-of, {} seat-side, {} registered ungated. {} further unit(s) are gated because they activate one (oneshots, targets).",
            must.len(),
            (&required & &must).len(),
            (&alternative & &must).len(),
            seat_side.len(),
            ungated.len(),
            (&gated - &must).len()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::ssot_nodes::fixture::{shipped, Table, CLEAN, GONE};
    use super::*;

    const SSOT_TEXT: &str = r#"
[containers]
engine = {}
[ports]
engine = 8500
front = 8200
[units."worker.service"]
extends = "job"
[unit_bases.job.Service]
Type = "oneshot"
[blade]
seat_side = ["browser"]
[blade.archetypes]
hybrid = ["gpu-serving", "svc"]
headless = "svc"
seat = []
[blade.requires]
engine = "gpu-serving"
[blade.any_of]
[blade.cpu_fallbacks]
engine = ["cpu"]
"#;
    const BROWSER: &str = "usr/lib/systemd/system/browser.service";
    const WORKER: &str = "usr/lib/systemd/system/worker.service";
    const ENGINE: &str = "usr/lib/systemd/system/engine.service";
    const PULL: &str = "usr/lib/systemd/system/pull.target";
    const FILES: [(&str, &str); 2] = [
        (BROWSER, "[Service]\nExecStart=x\n"),
        (WORKER, "[Service]\nType=@base\n"),
    ];

    fn unclassified(unit: &str) -> String {
        format!("unit '{unit}' is classified nowhere -- gate it in [blade.requires] or [blade.any_of], declare it in [blade].seat_side, or register the debt in [blade].ungated")
    }

    fn twice(unit: &str) -> String {
        format!("unit '{unit}' is classified more than once -- gated, any-of, seat-side and ungated are mutually exclusive")
    }

    fn unknown(label: &str, unit: &str) -> String {
        format!("{label} '{unit}', which is not a declared container or a shipped unit")
    }

    fn skipped(unit: &str, deps: &str, caps: &str) -> String {
        format!("unit '{unit}' activates {deps} but is missing their capability {caps} -- it would start where its dependency is condition-skipped")
    }

    fn unserved(port: &str, clients: &str) -> String {
        format!("seat-side browser binds '{port}', but every other unit naming it ({clients}) is capability-gated -- on a seat it serves nothing")
    }

    #[test]
    fn blade_coverage_rows() {
        let mut table = Table::default();
        let mut row =
            |case: &str, edits: &[(&str, &str)], files: &[(&str, &str)], want: &[&str]| {
                let mut toml = SSOT_TEXT.to_owned();
                for (from, to) in edits {
                    assert!(toml.contains(from), "{case}: no {from}");
                    toml = toml.replacen(from, to, 1);
                }
                table.row(case, blade_coverage, &toml, &[&FILES, files].concat(), want);
            };
        let (seat, gate, any) = (
            "seat_side = [\"browser\"]",
            "engine = \"gpu-serving\"",
            "[blade.any_of]",
        );
        let with = |more: &str| format!("{seat}\n{more}");
        let gated = |more: &str| format!("{gate}\n{more}");
        let either = |more: &str| format!("{any}\n{more}");

        row("a classified tree", &[], &[], &[
            "clean: 2 unit(s) require a classification: 1 gated, 0 any-of, 1 seat-side, 0 registered ungated. 0 further unit(s) are gated because they activate one (oneshots, targets).",
        ]);
        row(
            "a generated unit that stays up",
            &[("\"oneshot\"", "\"simple\"")],
            &[],
            &[&unclassified("worker")],
        );
        row(
            "a unit without a Type",
            &[],
            &[(WORKER, "[Service]\n")],
            &[&unclassified("worker")],
        );
        row(
            "a plain oneshot",
            &[],
            &[(WORKER, "[Service]\nType=oneshot\nType=simple\n")],
            CLEAN,
        );
        row(
            "a unit template",
            &[],
            &[("usr/lib/systemd/system/x@.service", "")],
            CLEAN,
        );
        row(
            "a container classified nowhere",
            &[("engine = {}", "engine = {}\nb = {}")],
            &[],
            &[&unclassified("b")],
        );
        row(
            "a registered container",
            &[("engine = {}", "engine = {}\nb = {}"), (seat, &with("ungated = [\" b \", \"\"]"))],
            &[],
            &["clean: 3 unit(s) require a classification: 1 gated, 0 any-of, 1 seat-side, 1 registered ungated. 0 further unit(s) are gated because they activate one (oneshots, targets)."],
        );
        for (case, from, to, want) in [
            ("a GPU unit with an empty fallback", "[\"cpu\"]", "[]", vec!["unit 'engine' requires 'gpu-serving' but declares no fallback in [blade.cpu_fallbacks] (task_2237)".to_owned()]),
            ("a GPU unit without a fallback", "engine = [\"cpu\"]", "", vec!["unit 'engine' requires 'gpu-serving' but declares no fallback in [blade.cpu_fallbacks] (task_2237)".to_owned()]),
            ("gated and ungated", seat, &with("ungated = [\"engine\"]"), vec![twice("engine")]),
            ("gated and seat-side", "[\"browser\"]", "[\"browser\", \"engine\"]", vec![twice("engine")]),
            ("seat-side and ungated", seat, &with("ungated = [\"browser\"]"), vec![twice("browser")]),
            ("gated both ways", any, &either("engine = [\"gpu-serving\", \"svc\"]"), vec![twice("engine")]),
            ("a gate for no unit", gate, &gated("ghost = \"svc\""), vec![unknown("[blade.requires] gates", "ghost")]),
            ("an any-of gate for no unit", any, &either("ghost = [\"gpu-serving\", \"svc\"]"), vec![unknown("[blade.any_of] gates", "ghost")]),
            ("a registered unit that is none", seat, &with("ungated = [\"ghost\"]"), vec![unknown("[blade].ungated names", "ghost")]),
            ("a seat-side unit that is none", "[\"browser\"]", "[\"browser\", \"ghost\"]", vec![unknown("[blade].seat_side names", "ghost")]),
            ("a gate without a capability", gate, "engine = []", vec!["[blade.requires].engine lists no capability -- an empty list gates nothing, so say so in [blade].seat_side instead".to_owned()]),
            ("a capability nothing grants", gate, "engine = [\"storage\"]", vec!["capability 'storage' (required by engine) is granted by NO archetype -- nothing could ever activate it".to_owned()]),
            ("a unit seat-side twice", "[\"browser\"]", "[\"browser\", \"browser\"]", vec!["[blade].seat_side lists a unit twice: browser".to_owned()]),
            ("a unit registered twice", seat, "ungated = [\"browser\", \"browser\"]", vec!["[blade].ungated lists a unit twice: browser".to_owned()]),
            ("an OR of none", any, &either("worker = []"), vec!["[blade.any_of].worker lists 0 distinct capabilities -- an OR of fewer than two is a plain [blade.requires] entry".to_owned()]),
            ("an OR of one", any, &either("worker = [\"svc\", \"svc\"]"), vec!["[blade.any_of].worker lists 1 distinct capability -- an OR of fewer than two is a plain [blade.requires] entry".to_owned()]),
            ("an any-of capability nothing grants", any, &either("worker = [\"svc\", \"floor\"]"), vec!["capability 'floor' (any-of for worker) is granted by NO archetype and is not in [blade].opt_in_caps -- nothing could ever activate it".to_owned()]),
            ("an opt-in nothing uses", seat, &with("opt_in_caps = [\"floor\"]"), vec!["[blade].opt_in_caps names 'floor', which no unit in [blade.requires] or [blade.any_of] uses -- dead weight".to_owned()]),
            ("an opt-in an archetype grants", seat, &with("opt_in_caps = [\"gpu-serving\"]"), vec!["[blade].opt_in_caps names 'gpu-serving', which an archetype already grants -- it is not an opt-in".to_owned()]),
        ] {
            let want: Vec<_> = want.iter().map(String::as_str).collect();
            row(case, &[(from, to)], &[], &want);
        }

        for key in ["Wants", "Requires", "BindsTo", "Requisite"] {
            let unit = format!("[Unit]\n{key}=other.service engine.service\n");
            row(
                key,
                &[],
                &[(PULL, &unit)],
                &[&skipped("pull", "engine", "gpu-serving")],
            );
        }
        let pull = (PULL, "[Unit]\nWants=engine.service\nAfter=other\n");
        row(
            "a unit only ordered after a gated one",
            &[],
            &[(PULL, "[Unit]\nAfter=engine.service\n")],
            CLEAN,
        );
        row(
            "a unit that degrades softly",
            &[(seat, &with("soft_ok = [\"pull\"]"))],
            &[pull],
            CLEAN,
        );
        row(
            "a seat-side unit that activates a gated one",
            &[],
            &[(BROWSER, "Wants=engine.service\n")],
            CLEAN,
        );
        row("a unit gated like what it activates", &[(gate, &gated("pull = [\"gpu-serving\"]")), ("[\"cpu\"]", "[\"cpu\"]\npull = \"x\"")], &[pull], &[
            "clean: 2 unit(s) require a classification: 1 gated, 0 any-of, 1 seat-side, 0 registered ungated. 1 further unit(s) are gated because they activate one (oneshots, targets).",
        ]);
        let opt_in = with("opt_in_caps = [\"floor\"]");
        let worker = either("worker = [\"svc\", \"floor\"]");
        let floor = [(seat, &*opt_in), (any, &*worker)];
        let light = (PULL, "Wants=worker.service\n");
        row(
            "an ungated unit that activates an any-of one",
            &floor,
            &[light],
            &[&skipped("pull", "worker", "svc")],
        );
        let pulls = gated("pull = \"svc\"");
        let served = [&floor[..], &[(gate, &*pulls)]].concat();
        row("an opt-in alternative its dependent need not hold", &served, &[light], &[
            "clean: 2 unit(s) require a classification: 1 gated, 0 any-of, 1 seat-side, 0 registered ungated. 2 further unit(s) are gated because they activate one (oneshots, targets).",
        ]);

        let binds = (BROWSER, "[Service]\nExecStart=x --port 8200\n");
        let dials = (
            ENGINE,
            "# 8201\n[Service]\nEnvironment=U=${MIOS_PORT_FRONT}\n",
        );
        row(
            "a pull and a port, both of a gated unit",
            &[],
            &[binds, dials, pull],
            &[
                &skipped("pull", "engine", "gpu-serving"),
                &unserved("front", "engine"),
            ],
        );
        let number = (ENGINE, "Environment=URL=http://localhost:8200\n");
        row(
            "a gated client by number",
            &[],
            &[(BROWSER, "Environment=MIOS_PORT_FRONT=8200\n"), number],
            &[&unserved("front", "engine")],
        );
        row(
            "a gated Quadlet client",
            &[],
            &[
                binds,
                ("usr/share/containers/systemd/engine.container", number.1),
            ],
            &[&unserved("front", "engine")],
        );
        for (case, client) in [
            ("a client only in a comment", "  # http://localhost:8200\n"),
            ("a port inside a longer number", "Environment=X=182000\n"),
        ] {
            row(case, &[], &[binds, (ENGINE, client)], CLEAN);
        }
        row(
            "an ungated client",
            &[],
            &[
                binds,
                number,
                (
                    WORKER,
                    "Type=oneshot\nEnvironment=URL=http://localhost:8200\n",
                ),
            ],
            CLEAN,
        );
        row(
            "a client that degrades softly",
            &[(seat, &with("soft_ok = [\"worker\"]"))],
            &[binds, (WORKER, "Type=oneshot\nExecStart=curl :8200\n")],
            &[&unserved("front", "worker")],
        );
        row(
            "a longer key with the port's prefix",
            &[("front = 8200", "front = 8200\nfront_admin = 8201")],
            &[
                (BROWSER, "ExecStart=x --port ${MIOS_PORTS_FRONT_ADMIN}\n"),
                number,
            ],
            CLEAN,
        );
        for (case, facing) in [
            (
                "a port a person opens",
                "[urls]\nfront = \"http://h:${MIOS_PORT_FRONT}/\"\n[containers]",
            ),
            (
                "the front door",
                "[ai]\nendpoint = \"http://h:${MIOS_PORTS_FRONT}/v1\"\n[containers]",
            ),
        ] {
            row(case, &[("[containers]", facing)], &[binds, dials], CLEAN);
        }
        row(
            "a tracked unit directory that is gone",
            &[],
            &[("usr/lib/systemd/system", GONE)],
            &["cannot run: usr/lib/systemd/system is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"],
        );

        for (case, toml, want) in [
            ("nothing to classify", "", "no containers and no long-running units found -- the gate would pass vacuously over an empty set"),
            ("a mistyped blade table", "blade = 3\n[containers]\na = {}\n", "cannot run: usr/share/mios/mios.toml: blade must be a table, got 3"),
            ("a mistyped list", "blade.ungated = 3\n[containers]\na = {}\n", "cannot run: usr/share/mios/mios.toml: ungated must be a list, got 3"),
            ("no SSOT", GONE, "cannot run: <root>/usr/share/mios/mios.toml: No such file or directory (os error 2)"),
        ] {
            table.row(case, blade_coverage, toml, &[], &[want]);
        }
        table.finish();
    }

    #[test]
    fn shipped_declarations() {
        let (root, data) = shipped();
        let mut table = Table::default();
        let data = data.as_table().unwrap();
        let blade = super::table(data, "blade").unwrap();
        let (requires, any_of) = (
            caps(&blade, "requires").unwrap(),
            caps(&blade, "any_of").unwrap(),
        );
        let gated = |unit: &str| requires.contains_key(unit) || any_of.contains_key(unit);
        let list = |key| trimmed(names(&blade, key).unwrap());
        let units = units_in(&root, UNIT_DIR).unwrap();
        let running = long_running(data, &units).unwrap();

        let grants = caps(&blade, "archetypes").unwrap();
        table.same("what a seat grants", &grants["endpoint"], &Vec::new());
        table.same("the ungated register", list("ungated"), Vec::new());
        for unit in ["mios-llm-heavy", "mios-llm-worker@"] {
            let gpu = requires[unit].iter().any(|c| c == "gpu-serving");
            table.same(unit, gpu, true);
        }
        let containers = names(data, "containers").unwrap();
        let front = list("seat_side").iter().any(|u| u == "mios-agent-pipe");
        table.same("the front door is seat-side", front, true);
        table.same("more than 10 long-running units", running.len() > 10, true);
        for (unit, stays_up, is_gated) in [
            ("mios-agent-pipe", true, false),
            ("mios-pgvector-backup", false, true),
        ] {
            table.same(
                unit,
                (running.contains(unit), gated(unit)),
                (stays_up, is_gated),
            );
        }
        for unit in list("soft_ok") {
            let known = containers.contains(&unit) || units.iter().any(|u| u.stem == unit);
            table.same(&unit, known, true);
        }
        table.same(
            "opt-in capabilities",
            list("opt_in_caps"),
            vec!["seat-floor".to_owned()],
        );
        let light = vec!["service-plane".to_owned(), "seat-floor".to_owned()];
        table.same(
            "the light lane's alternatives",
            &any_of["mios-llm-light"],
            &light,
        );
        table.finish();
    }
}
