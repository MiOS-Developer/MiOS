// AI-hint: Quadlet and address gates: every container named after its unit, a justified and capped privileged roster, and one canonical [urls] answer per port.
// AI-related: src/mios-rs/mios-gate/src/port/support.rs, usr/share/mios/mios.toml, usr/share/containers/systemd
use super::support::{at, port_keys, repr, repr_str, ssot, text, text_lossy, Check, Ctx, SSOT};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[
    ("container-names", |c| or_cannot_run(container_names(c))),
    ("privileged-quadlets", |c| {
        or_cannot_run(privileged_quadlets(c))
    }),
    ("service-urls", |c| or_cannot_run(service_urls(c))),
];
pub const TOOLS: &[super::Tool] = &[];

const QUADLETS: &str = "usr/share/containers/systemd";

fn or_cannot_run(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

/// The table at `dotted`, empty when absent; anything else there is an error.
fn table(data: &Value, dotted: &str) -> Result<Table, String> {
    let mut node = data;
    for key in dotted.split('.') {
        match node.get(key) {
            None => return Ok(Table::new()),
            Some(next) if next.is_table() => node = next,
            Some(_) => return Err(format!("{SSOT}: [{dotted}] is not a table")),
        }
    }
    Ok(node.as_table().cloned().unwrap_or_default())
}

/// The array at `dotted`, empty when absent; anything else there is an error.
fn array<'a>(data: &'a Value, dotted: &str) -> Result<&'a [Value], String> {
    match at(data, dotted) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(format!("{SSOT}: {dotted} is not an array")),
    }
}

/// Python's `str()` of a TOML value.
fn str_of(value: &Value) -> String {
    value.as_str().map_or_else(|| repr(value), str::to_owned)
}

/// File name and text of every `.container` file in `dir`, by name; none when there is no `dir`.
fn container_files(dir: &Path) -> Result<Vec<(String, String)>, String> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| failed(dir, e))? {
        let entry = entry.map_err(|e| failed(dir, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".container") {
            let path = entry.path();
            let body = text_lossy(&path).map_err(|e| failed(&path, e))?;
            files.push((name, body.replace("\r\n", "\n").replace('\r', "\n")));
        }
    }
    files.sort();
    Ok(files)
}

/// A template unit has no single container: it names the instantiated form.
fn expected_name(unit: &str) -> String {
    match unit.strip_suffix('@') {
        Some(base) => format!("{base}-%i"),
        None => unit.to_owned(),
    }
}

fn container_names(ctx: &Ctx) -> Result<Check, String> {
    let root = ctx.root.display();
    let mut declared = BTreeMap::new();
    let mut gated_off = BTreeSet::new();
    if ctx.root.join(SSOT).is_file() {
        let data = ssot(&ctx.root)?;
        for (unit, block) in table(&data, "containers")? {
            if let Some(container) = block.get("Container").and_then(Value::as_table) {
                let name = container.get("ContainerName").map(str_of);
                declared.insert(unit, name.unwrap_or_default());
            }
        }
        for (unit, on) in table(&data, "quadlets.enable")? {
            if on.as_bool() == Some(false) {
                gated_off.insert(unit);
            }
        }
    }
    let mut rendered = BTreeMap::new();
    for dir in [QUADLETS.to_owned(), format!("{QUADLETS}/users")] {
        for (file, body) in container_files(&ctx.root.join(dir))? {
            if file.starts_with('.') {
                continue;
            }
            let name = body
                .split('\n')
                .find_map(|l| l.strip_prefix("ContainerName="));
            let unit = file.strip_suffix(".container").unwrap_or(&file);
            rendered.insert(unit.to_owned(), name.unwrap_or_default().trim().to_owned());
        }
    }
    if declared.is_empty() {
        return Err(format!(
            "no [containers.*.Container] blocks found under {root}"
        ));
    }
    if rendered.is_empty() {
        return Err(format!("no rendered .container files found under {root}"));
    }

    let mut problems = Vec::new();
    for (unit, got) in &declared {
        let want = expected_name(unit);
        if got.is_empty() {
            problems.push(format!(
                "{unit}: no ContainerName in the SSOT -- Quadlet would name it 'systemd-{unit}', which no `systemctl` name matches"
            ));
        } else if *got != want {
            problems.push(format!(
                "{unit}: SSOT ContainerName is {}, expected {}",
                repr_str(got),
                repr_str(&want)
            ));
        }
    }
    for (unit, got) in &rendered {
        let want = expected_name(unit);
        if got.is_empty() {
            problems.push(format!(
                "{unit}.container: rendered unit declares no ContainerName"
            ));
        } else if *got != want {
            problems.push(format!(
                "{unit}.container: rendered ContainerName is {}, expected {}",
                repr_str(got),
                repr_str(&want)
            ));
        }
    }
    for unit in declared.keys() {
        if !rendered.contains_key(unit) && !gated_off.contains(unit) {
            problems.push(format!(
                "{unit}: enabled in the SSOT but no rendered .container -- regenerate"
            ));
        }
    }
    let off = declared.keys().filter(|u| gated_off.contains(*u)).count();
    let summary = format!(
        "every Quadlet names its own container (ssot={} rendered={} gated-off={off})",
        declared.len(),
        rendered.len()
    );
    Ok(Check::of(problems, summary))
}

/// Units that run as root or carry an elevation directive without being on the roster.
fn undeclared_privileged(
    ctx: &Ctx,
    data: &Value,
    roster: &[(String, String)],
) -> Result<Vec<String>, String> {
    let elevated = array(data, "security.privileged_quadlets.elevated")?;
    if elevated.iter().any(|e| e.is_array() || e.is_table()) {
        return Err(format!("{SSOT}: elevated holds a nested array or table"));
    }
    let directives = array(data, "security.privileged_quadlets.elevation_directives")?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<&str>>>()
        .ok_or_else(|| format!("{SSOT}: elevation_directives holds a non-string"))?;
    let mut out = Vec::new();
    for dir in [QUADLETS, "etc/containers/systemd"] {
        for (name, body) in container_files(&ctx.root.join(dir))? {
            let lines: Vec<&str> = body.split('\n').map(str::trim).collect();
            let lines = || lines.iter().filter(|l| !l.starts_with('#'));
            let user = lines().find_map(|l| l.strip_prefix("User="));
            let user = user.unwrap_or_default().trim();
            // `AddDevice=` with no value clears the list instead of adding to it.
            let carries = directives.iter().find(|&&x| {
                let start = x.replace(' ', "");
                lines().any(|l| {
                    (l.replace(' ', "").starts_with(&start) && !(x.ends_with('=') && *l == x))
                        || (x.starts_with("--") && l.contains(x))
                })
            });
            let listed = roster.iter().any(|(unit, _)| *unit == name)
                || elevated.iter().any(|e| e.as_str() == Some(&name));
            if listed || (carries.is_none() && !["", "root", "0"].contains(&user)) {
                continue;
            }
            let why = match carries {
                Some(x) => format!("carries {x}"),
                None => format!("runs as root (User={user})"),
            };
            out.push(format!(
                "VIOLATION: Quadlet '{name}' {why} but is in neither [security.privileged_quadlets].root nor .elevated"
            ));
        }
    }
    Ok(out)
}

fn privileged_quadlets(ctx: &Ctx) -> Result<Check, String> {
    let path = ctx.root.join(SSOT);
    if !path.is_file() {
        return Err(format!(
            "VIOLATION: {SSOT} not found under {}",
            ctx.root.display()
        ));
    }
    let data = ssot(&ctx.root)?;
    let entry = Regex::new(r#""([^"]+\.container)"\s*,?\s*(#.*)?"#).map_err(|e| e.to_string())?;

    // The justifications are comments, which a TOML parser drops, so the block is read as lines.
    let (mut in_block, mut in_roster) = (false, false);
    let mut ceiling: Option<i64> = None;
    let mut roster = Vec::new();
    for line in text(&path)?.lines().map(str::trim) {
        if line == "[security.privileged_quadlets]" {
            in_block = true;
            continue;
        }
        if in_block && line.starts_with('[') {
            (in_block, in_roster) = (false, false);
        }
        if !in_block {
            continue;
        }
        if line.starts_with("max_privileged_root") {
            if let [_, value] = line.split('=').collect::<Vec<_>>()[..] {
                ceiling = value.trim().replace('_', "").parse().ok().or(ceiling);
            }
        } else if line.starts_with("root = [") {
            in_roster = true;
            continue;
        }
        if in_roster && line.starts_with(']') {
            in_roster = false;
        } else if in_roster {
            if let Some(m) = entry.captures(line) {
                let comment = m.get(2).map_or("", |c| c.as_str());
                roster.push((m[1].to_owned(), comment.to_owned()));
            }
        }
    }

    let mut problems = undeclared_privileged(ctx, &data, &roster)?;
    let count = roster.len();
    match ceiling {
        None => problems.push(
            "VIOLATION: [security.privileged_quadlets].max_privileged_root is not declared".into(),
        ),
        Some(max) if i64::try_from(count).map_or(true, |n| n > max) => problems.push(format!(
            "VIOLATION: privileged root count ({count}) exceeds max_privileged_root ceiling ({max})"
        )),
        Some(_) => {}
    }
    for (unit, comment) in &roster {
        let reason = comment.trim_matches(['#', ' ']).trim();
        if reason.chars().count() < 5 {
            problems.push(format!(
                "VIOLATION: privileged Quadlet '{unit}' lacks required capability justification comment"
            ));
        }
    }
    let summary = format!(
        "Privileged Quadlets register minimal & justified (entries={count}, max_ceiling={})",
        ceiling.unwrap_or_default()
    );
    Ok(Check::of(problems, summary))
}

fn service_urls(ctx: &Ctx) -> Result<Check, String> {
    let data = ssot(&ctx.root)?;
    let ports = table(&data, "ports")?;
    let mut urls = Vec::new();
    for (key, value) in table(&data, "urls")? {
        if let Value::String(url) = value {
            urls.push((key, url));
        }
    }
    urls.sort();
    let keys = port_keys(&data);
    // The retired MIOS_PORT_<KEY> spelling is an input alias, not a canonical address.
    let port_var = Regex::new(r"\$\{MIOS_PORTS_([A-Z0-9_]+)\}").map_err(|e| e.to_string())?;
    let covered: BTreeSet<String> = urls
        .iter()
        .flat_map(|(_, url)| port_var.captures_iter(url))
        .map(|m| m[1].to_lowercase())
        .filter(|key| keys.contains(key))
        .collect();
    let mut register: Vec<String> = array(&data, "urls.non_addressable")?
        .iter()
        .map(|v| str_of(v).trim().to_owned())
        .filter(|key| !key.is_empty())
        .collect();
    register.sort();
    let registered: BTreeSet<String> = register.iter().cloned().collect();

    let mut found = Vec::new();
    if keys.is_empty() {
        found.push(
            "[ports] declares no numeric port -- the gate would pass vacuously over an empty set"
                .to_owned(),
        );
    } else {
        let twice: BTreeSet<&str> = register
            .windows(2)
            .filter(|pair| pair[0] == pair[1])
            .map(|pair| pair[0].as_str())
            .collect();
        if !twice.is_empty() {
            let twice: Vec<_> = twice.into_iter().collect();
            found.push(format!(
                "[urls].non_addressable lists a key twice: {}",
                twice.join(", ")
            ));
        }
        for key in registered.difference(&keys) {
            found.push(format!("[urls].non_addressable names '{key}', which is not a [ports] key -- a register entry must name a port that exists"));
        }
        for key in covered.intersection(&registered) {
            found.push(format!("port '{key}' has a [urls] entry AND sits in non_addressable -- two answers is the drift this gate exists to prevent"));
        }
        for key in &keys {
            if !covered.contains(key) && !registered.contains(key) {
                found.push(format!("port '{key}' has no canonical [urls] address and is not in [urls].non_addressable -- state how it is addressed"));
            }
        }
    }
    for (key, url) in &urls {
        match url.split_once("://") {
            None => found.push(format!("[urls].{key} is not a URL: {}", repr_str(url))),
            Some(("http" | "https", _)) => {}
            Some((scheme, _)) => found.push(format!("[urls].{key} uses the {scheme} scheme -- [urls] is the browser-openable surface, so an inter-service address belongs on the key its consumers already resolve")),
        }
    }

    let by_number: BTreeMap<i64, &str> = ports
        .iter()
        .filter_map(|(key, v)| {
            let number = v.as_integer().or_else(|| v.as_bool().map(i64::from))?;
            Some((number, key.as_str()))
        })
        .collect();
    let bare = Regex::new(r"(?:https?|ws|postgresql)://(?:localhost|127\.0\.0\.1)[:/]?(\d+)")
        .map_err(|e| e.to_string())?;
    baked_ports(&data, "", &bare, &by_number, &mut found);

    let findings = found.iter().map(|f| format!("check_service_urls: {f}"));
    let summary = format!(
        "{} port(s): {} addressed by [urls], {} registered non-addressable",
        keys.len(),
        covered.len(),
        register.len()
    );
    Ok(Check::of(findings.collect(), summary))
}

/// Localhost URLs below `node` that spell one of our ports as a number, which no overlay can move.
fn baked_ports(
    node: &Value,
    path: &str,
    bare: &Regex,
    ports: &BTreeMap<i64, &str>,
    found: &mut Vec<String>,
) {
    let below = |key: &str| {
        let dot = if path.is_empty() { "" } else { "." };
        format!("{path}{dot}{key}")
    };
    match node {
        Value::Table(t) => {
            for (key, v) in t {
                baked_ports(v, &below(key), bare, ports, found);
            }
        }
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                baked_ports(v, &below(&format!("[{i}]")), bare, ports, found);
            }
        }
        // Rendered unit bodies carry ${VAR:-N} defaults by design.
        Value::String(s)
            if !["units.", "containers.", "comment"]
                .iter()
                .any(|x| path.contains(x)) =>
        {
            for m in bare.captures_iter(s) {
                let Ok(number) = m[1].parse::<i64>() else {
                    continue;
                };
                if let Some(key) = ports.get(&number) {
                    found.push(format!(
                        "{path} hardcodes :{number} instead of ${{MIOS_PORTS_{}}} -- an /etc/mios overlay cannot move a baked port, so the service can never be offloaded",
                        key.to_uppercase()
                    ));
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the registered check over a tree holding `ssot` and the named Quadlets.
    fn run(name: &str, ssot: &str, units: &[(&str, &str)]) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        let quadlets = tmp.path().join(QUADLETS);
        std::fs::create_dir_all(&quadlets).unwrap();
        std::fs::create_dir_all(tmp.path().join("usr/share/mios")).unwrap();
        std::fs::write(tmp.path().join(SSOT), ssot).unwrap();
        for (unit, body) in units {
            std::fs::write(quadlets.join(unit), body).unwrap();
        }
        let check = CHECKS.iter().find(|c| c.0 == name).unwrap().1;
        check(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        })
    }

    #[test]
    fn a_container_is_named_after_its_unit() {
        let toml = "[containers.\"w@\".Container]\nContainerName = \"w-%i\"\n[containers.off.Container]\nContainerName = \"off\"\n[quadlets.enable]\noff = false\n";
        let ok = run(
            "container-names",
            toml,
            &[("w@.container", "[Container]\r\nContainerName=w-%i\r\n")],
        );
        assert!(ok.findings.is_empty() && ok.cannot_run.is_none(), "{ok:?}");
        assert_eq!(
            ok.summary,
            "every Quadlet names its own container (ssot=2 rendered=1 gated-off=1)"
        );

        let toml = "[containers.a.Container]\n[containers.b.Container]\nContainerName = \"x\"\n";
        let bad = run(
            "container-names",
            toml,
            &[("b.container", "ContainerName=y\n"), ("c.container", "")],
        );
        assert_eq!(bad.findings, [
            "a: no ContainerName in the SSOT -- Quadlet would name it 'systemd-a', which no `systemctl` name matches",
            "b: SSOT ContainerName is 'x', expected 'b'",
            "b.container: rendered ContainerName is 'y', expected 'b'",
            "c.container: rendered unit declares no ContainerName",
            "a: enabled in the SSOT but no rendered .container -- regenerate",
        ]);
        assert!(run("container-names", toml, &[]).cannot_run.is_some());
        assert!(run("container-names", "", &[("c.container", "")])
            .cannot_run
            .is_some());
    }

    #[test]
    fn a_privileged_unit_is_listed_justified_and_under_the_ceiling() {
        let toml = |max: &str, why: &str| {
            format!("[security.privileged_quadlets]\n{max}\nroot = [\n  \"r.container\", {why}\n]\nelevated = [\"e.container\"]\nelevation_directives = [\"AddDevice=\", \"--privileged\"]\n")
        };
        let clean = [
            ("r.container", "[Container]\n"),
            ("e.container", "User=900\nAddDevice=/dev/kvm\n"),
            (
                "u.container",
                "User=900\nAddDevice=\n# PodmanArgs=--privileged\n",
            ),
        ];
        let ok = run(
            "privileged-quadlets",
            &toml("max_privileged_root = 1", "# needs uid 0"),
            &clean,
        );
        assert!(ok.findings.is_empty() && ok.cannot_run.is_none(), "{ok:?}");
        assert_eq!(
            ok.summary,
            "Privileged Quadlets register minimal & justified (entries=1, max_ceiling=1)"
        );

        let bad = run(
            "privileged-quadlets",
            &toml("max_privileged_root = 0", "# why"),
            &[
                ("p.container", "User=900\nPodmanArgs=--init --privileged\n"),
                ("q.container", "User=root\n"),
            ],
        );
        assert_eq!(bad.findings, [
            "VIOLATION: Quadlet 'p.container' carries --privileged but is in neither [security.privileged_quadlets].root nor .elevated",
            "VIOLATION: Quadlet 'q.container' runs as root (User=root) but is in neither [security.privileged_quadlets].root nor .elevated",
            "VIOLATION: privileged root count (1) exceeds max_privileged_root ceiling (0)",
            "VIOLATION: privileged Quadlet 'r.container' lacks required capability justification comment",
        ]);
        let nested = "[security.privileged_quadlets]\nmax_privileged_root = 1\nelevated = [[\"e.container\"]]\n";
        assert!(run("privileged-quadlets", nested, &[]).cannot_run.is_some());
        // A ceiling that is not a bare number does not count as declared.
        let none = run(
            "privileged-quadlets",
            &toml("max_privileged_root = 1 # cap", "# needs uid 0"),
            &[],
        );
        assert_eq!(
            none.findings,
            ["VIOLATION: [security.privileged_quadlets].max_privileged_root is not declared"]
        );
    }

    #[test]
    fn a_port_has_one_movable_address_or_a_registered_reason() {
        let ok = run("service-urls", "[ports]\na = 1\nb = 2\nstack_id = 0\n[urls]\na = \"http://localhost:${MIOS_PORTS_A}\"\nnon_addressable = [\" b \", \"\"]\n[units.x]\ny = \"http://localhost:1\"\n", &[]);
        assert!(ok.findings.is_empty() && ok.cannot_run.is_none(), "{ok:?}");
        assert_eq!(
            ok.summary,
            "2 port(s): 1 addressed by [urls], 1 registered non-addressable"
        );

        let bad = run("service-urls", "[ports]\na = 1\nb = 2\n[urls]\na = \"http://x:${MIOS_PORTS_A}\"\ndb = \"postgresql://h/d\"\nold = \"${MIOS_PORT_B}\"\nnon_addressable = [\"a\", \"g\", \"g\"]\n[x]\ny = [\"ws://127.0.0.1:2/\"]\n", &[]);
        assert_eq!(bad.findings, [
            "[urls].non_addressable lists a key twice: g",
            "[urls].non_addressable names 'g', which is not a [ports] key -- a register entry must name a port that exists",
            "port 'a' has a [urls] entry AND sits in non_addressable -- two answers is the drift this gate exists to prevent",
            "port 'b' has no canonical [urls] address and is not in [urls].non_addressable -- state how it is addressed",
            "[urls].db uses the postgresql scheme -- [urls] is the browser-openable surface, so an inter-service address belongs on the key its consumers already resolve",
            "[urls].old is not a URL: '${MIOS_PORT_B}'",
            "x.y.[0] hardcodes :2 instead of ${MIOS_PORTS_B} -- an /etc/mios overlay cannot move a baked port, so the service can never be offloaded",
        ].map(|f| format!("check_service_urls: {f}")));

        let empty = run("service-urls", "[urls]\n", &[]);
        assert_eq!(empty.findings, ["check_service_urls: [ports] declares no numeric port -- the gate would pass vacuously over an empty set"]);
        assert!(run("service-urls", "ports = [", &[]).cannot_run.is_some());
    }
}
