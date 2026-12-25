// AI-hint: Blade coverage: every container and long-running unit is capability-gated, seat-side or registered ungated, and nothing starts, or serves only, a unit gated off.
use super::support::{repr, ssot, Check, Ctx, SSOT};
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

/// The entries of `dir` with a suffix, by file name. Directories and dangling links are passed
/// over; a file that cannot be read is an error.
fn units_in(dir: &Path) -> Result<Vec<Unit>, String> {
    if !dir.is_dir() {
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
    let units = units_in(&root.join(UNIT_DIR))?;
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
    namers.extend(units_in(&root.join(QUADLET_DIR))?);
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
    use super::*;

    const CLEAN: &str = r#"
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
hybrid = ["gpu-serving"]
[blade.requires]
engine = "gpu-serving"
[blade.cpu_fallbacks]
engine = ["cpu"]
"#;

    fn run(toml: &str, units: &[(&str, &str)]) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        let ssot = format!("{SSOT}\0{toml}");
        let units = units
            .iter()
            .map(|(name, body)| format!("{UNIT_DIR}/{name}\0{body}"));
        for file in units.chain([ssot]) {
            let (path, body) = file.split_once('\0').unwrap();
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        blade_coverage(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        })
    }

    #[test]
    fn a_classified_tree_is_clean_and_an_unclassified_unit_is_named() {
        let units = [
            ("browser.service", "[Service]\nExecStart=x\n"),
            ("worker.service", "[Service]\nType=@base\n"),
        ];
        let clean = run(CLEAN, &units);
        assert_eq!((clean.findings, clean.cannot_run), (vec![], None));
        assert_eq!(
            clean.summary,
            "2 unit(s) require a classification: 1 gated, 0 any-of, 1 seat-side, 0 registered ungated. 0 further unit(s) are gated because they activate one (oneshots, targets)."
        );
        let broken = run(&CLEAN.replace("\"oneshot\"", "\"simple\""), &units);
        assert_eq!(
            broken.findings,
            ["unit 'worker' is classified nowhere -- gate it in [blade.requires] or [blade.any_of], declare it in [blade].seat_side, or register the debt in [blade].ungated"]
        );
    }

    #[test]
    fn a_unit_activating_or_serving_only_a_gated_one_is_found() {
        let units = [
            ("browser.service", "[Service]\nExecStart=x --port 8200\n"),
            (
                "engine.service",
                "# 8201\n[Service]\nEnvironment=U=${MIOS_PORT_FRONT}\n",
            ),
            ("pull.target", "[Unit]\nWants=engine.service\nAfter=other\n"),
        ];
        assert_eq!(
            run(CLEAN, &units).findings,
            [
                "unit 'pull' activates engine but is missing their capability gpu-serving -- it would start where its dependency is condition-skipped",
                "seat-side browser binds 'front', but every other unit naming it (engine) is capability-gated -- on a seat it serves nothing",
            ]
        );
        let human = format!("{CLEAN}[urls]\nfront = \"http://h:${{MIOS_PORT_FRONT}}/\"\n");
        assert_eq!(run(&human, &units).findings.len(), 1);
    }

    #[test]
    fn an_opt_in_alternative_is_clean_until_unused_ungranted_or_gated_twice() {
        const ANY: &str = "[blade.any_of]\nengine = [\"gpu-serving\", \"seat\"]\n";
        let opt_in = |caps: &str| format!("[blade]\nopt_in_caps = [{caps}]");
        let clean = CLEAN
            .replace("engine = \"gpu-serving\"\n", "")
            .replace("[blade]", &opt_in("\"seat\""))
            .replace("engine = [\"cpu\"]\n", "")
            + ANY;
        let units = [("browser.service", "[Service]\nExecStart=x\n")];
        assert_eq!(run(&clean, &units).findings, Vec::<String>::new());
        let twice = "[blade.requires]\nengine = \"gpu-serving\"";
        for (broken, why) in [
            (
                clean.replace("[\"seat\"]", "[\"seat\", \"ghost\"]"),
                "names 'ghost', which no unit",
            ),
            (
                clean.replace("[\"seat\"]", "[]"),
                "capability 'seat' (any-of for engine) is granted by NO archetype",
            ),
            (
                clean.replace("[blade.requires]", twice),
                "unit 'engine' is classified more than once",
            ),
        ] {
            let found = run(&broken, &units).findings;
            assert!(found.iter().any(|f| f.contains(why)), "{why}: {found:?}");
        }
    }

    #[test]
    fn an_empty_or_mistyped_subject_is_not_clean() {
        assert_eq!(
            run("", &[]).findings,
            ["no containers and no long-running units found -- the gate would pass vacuously over an empty set"]
        );
        assert!(run("blade = 3\n[containers]\na = {}\n", &[])
            .cannot_run
            .is_some());
    }
}
