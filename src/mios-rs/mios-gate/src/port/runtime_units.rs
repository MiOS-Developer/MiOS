// AI-hint: Quadlet and address gates: every container named after its unit, a justified and capped privileged roster, and one canonical [urls] answer per port.
// AI-related: src/mios-rs/mios-gate/src/port/support.rs, usr/share/mios/mios.toml, usr/share/containers/systemd
use super::support::{at, port_keys, repr, repr_str, ssot, text, text_lossy, Check, Ctx, SSOT};
use mios_resolver::emit::resolve_sole_reference;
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
    let (mut read, mut out) = (0, Vec::new());
    for dir in [QUADLETS, "etc/containers/systemd"] {
        for (name, body) in container_files(&ctx.root.join(dir))? {
            read += 1;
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
    if read == 0 {
        return Err(format!(
            "no .container file in {QUADLETS} or etc/containers/systemd -- render the Quadlets first"
        ));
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

    let count = roster.len();
    let declared = array(&data, "security.privileged_quadlets.root")?;
    let declared = declared.iter().map(Value::as_str);
    if !declared.eq(roster.iter().map(|(unit, _)| Some(unit.as_str()))) {
        return Err(format!(
            "{SSOT}: [security.privileged_quadlets].root cannot be read line by line -- write one \"NAME.container\", # reason on each line"
        ));
    }
    let mut problems = undeclared_privileged(ctx, &data, &roster)?;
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
        // An entry may name the key that declares the address.
        let address = resolve_sole_reference(&data, url).unwrap_or_default();
        match address.split_once("://") {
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
pub(super) mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Writes one file; "-> TARGET" makes it a link.
    pub fn plant(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if path.symlink_metadata().is_ok() {
            std::fs::remove_file(&path).unwrap();
        }
        match body.strip_prefix("-> ") {
            Some(target) => std::os::unix::fs::symlink(target, path).unwrap(),
            None => std::fs::write(path, body).unwrap(),
        }
    }

    /// Compares each row's (case, tree, result, wanted outcome) and names every one that differs.
    /// An outcome is "clean: SUMMARY", "cannot run: WHY" or the findings, one a line, with ROOT
    /// for the tree; a trailing * in the wanted one stands for any text.
    pub fn judge<'a>(rows: impl IntoIterator<Item = (&'a str, PathBuf, Check, &'a str)>) {
        let mut failed = Vec::new();
        for (case, root, check, want) in rows {
            let got = match check.cannot_run {
                Some(why) => format!("cannot run: {why}"),
                None if check.findings.is_empty() => format!("clean: {}", check.summary),
                None => check.findings.join("\n"),
            };
            let got = got.replace(&root.display().to_string(), "ROOT");
            if !match want.strip_suffix('*') {
                Some(start) => got.starts_with(start),
                None => got == want,
            } {
                failed.push(format!("{case}\n  got  {got}\n  want {want}"));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }

    /// Case, mios.toml (none when empty), units (a name goes in the Quadlet directory), outcome.
    type Row<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], &'a str);

    /// Runs each named check over its rows, all of them before any failure is reported.
    fn run(tables: &[(&str, &[Row])]) {
        let rows = tables.iter().flat_map(|(name, rows)| {
            let check = CHECKS.iter().find(|c| c.0 == *name).unwrap().1;
            rows.iter().map(move |row| (check, row))
        });
        judge(rows.map(|(check, (case, ssot, units, want))| {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().to_owned();
            if !ssot.is_empty() {
                plant(&root, SSOT, ssot);
            }
            for (unit, body) in *units {
                let nested = unit.starts_with("etc/");
                let rel = if nested {
                    (*unit).into()
                } else {
                    format!("{QUADLETS}/{unit}")
                };
                plant(&root, &rel, body);
            }
            let args = Vec::new();
            (*case, root.clone(), check(&Ctx { root, args }), *want)
        }));
    }

    /// The shipped [security.privileged_quadlets] table.
    fn shipped_policy() -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let ssot = std::fs::read_to_string(root.join(SSOT)).unwrap();
        let from = &ssot[ssot.find("\n[security.privileged_quadlets]\n").unwrap() + 1..];
        from[..from.find("\n[").unwrap()].to_owned()
    }

    #[test]
    fn a_container_is_named_and_a_privileged_one_is_listed() {
        const A: &str = "[containers.a.Container]\nContainerName = \"a\"\n";
        const A_UNIT: (&str, &str) = ("a.container", "[Container]\nContainerName=a\n");
        const OFF: &str = "[containers.a.Container]\nContainerName = \"a\"\n[containers.off.Container]\nContainerName = \"off\"\n[quadlets.enable]\noff = false\n";
        const NAMELESS_OFF: &str = "[containers.a.Container]\nContainerName = \"a\"\n[containers.off.Container]\n[quadlets.enable]\noff = false\n";
        const TWO: &str =
            "[containers.a.Container]\n[containers.b.Container]\nContainerName = \"x\"\n";
        let names: &[Row] = &[
            ("a matching pair", A, &[A_UNIT], "clean: every Quadlet names its own container (ssot=1 rendered=1 gated-off=0)"),
            (
                "a template names the instantiated form; a gated-off one renders nothing",
                "[containers.\"w@\".Container]\nContainerName = \"w-%i\"\n[containers.off.Container]\nContainerName = \"off\"\n[quadlets.enable]\noff = false\n",
                &[("w@.container", "[Container]\r\nContainerName=w-%i\r\n")],
                "clean: every Quadlet names its own container (ssot=2 rendered=1 gated-off=1)",
            ),
            ("a gated-off one that did render", OFF, &[A_UNIT, ("off.container", "ContainerName=off\n")], "clean: every Quadlet names its own container (ssot=2 rendered=2 gated-off=1)"),
            ("a user's Quadlet and a hidden file", A, &[A_UNIT, ("users/u.container", "ContainerName=u\n"), (".x.container", "")], "clean: every Quadlet names its own container (ssot=1 rendered=2 gated-off=0)"),
            ("no name in the SSOT", "[containers.a.Container]\n", &[A_UNIT], "a: no ContainerName in the SSOT -- Quadlet would name it 'systemd-a', which no `systemctl` name matches"),
            ("no name in the rendered unit", A, &[("a.container", "[Container]\n")], "a.container: rendered unit declares no ContainerName"),
            ("another name in the SSOT", "[containers.a.Container]\nContainerName = \"x\"\n", &[A_UNIT], "a: SSOT ContainerName is 'x', expected 'a'"),
            ("another name in the rendered unit", A, &[("a.container", "ContainerName=x\n")], "a.container: rendered ContainerName is 'x', expected 'a'"),
            (
                "a template named after its own key",
                "[containers.\"w@\".Container]\nContainerName = \"w@\"\n",
                &[("w@.container", "ContainerName=w@\n")],
                "w@: SSOT ContainerName is 'w@', expected 'w-%i'\nw@.container: rendered ContainerName is 'w@', expected 'w-%i'",
            ),
            ("a gated-off one without a name", NAMELESS_OFF, &[A_UNIT], "off: no ContainerName in the SSOT -- Quadlet would name it 'systemd-off', which no `systemctl` name matches"),
            ("an enabled one that did not render", "[containers.a.Container]\nContainerName = \"a\"\n[containers.b.Container]\nContainerName = \"b\"\n", &[A_UNIT], "b: enabled in the SSOT but no rendered .container -- regenerate"),
            (
                "every fault at once",
                TWO,
                &[("b.container", "ContainerName=y\n"), ("c.container", "")],
                "a: no ContainerName in the SSOT -- Quadlet would name it 'systemd-a', which no `systemctl` name matches\nb: SSOT ContainerName is 'x', expected 'b'\nb.container: rendered ContainerName is 'y', expected 'b'\nc.container: rendered unit declares no ContainerName\na: enabled in the SSOT but no rendered .container -- regenerate",
            ),
            ("nothing rendered", TWO, &[], "cannot run: no rendered .container files found under ROOT"),
            ("no container in the SSOT", "x = 1\n", &[A_UNIT], "cannot run: no [containers.*.Container] blocks found under ROOT"),
            ("an empty tree", "", &[], "cannot run: no [containers.*.Container] blocks found under ROOT"),
        ];

        let policy = |max: &str, root: &str| {
            format!("[security.privileged_quadlets]\n{max}\nroot = [{root}]\nelevated = [\"e.container\"]\nelevation_directives = [\"AddDevice=\", \"--privileged\"]\n")
        };
        let justified = "\n  \"r.container\", # needs uid 0\n";
        let one = policy("max_privileged_root = 1", justified);
        let shipped = shipped_policy();
        let privileged: &[Row] = &[
            (
                "listed, elevated and plain units",
                &one,
                &[("r.container", "[Container]\n"), ("e.container", "User=900\nAddDevice=/dev/kvm\n"), ("u.container", "User=900\nAddDevice=\n# PodmanArgs=--privileged\n")],
                "clean: Privileged Quadlets register minimal & justified (entries=1, max_ceiling=1)",
            ),
            (
                "unlisted units, a low ceiling and a thin reason",
                &policy("max_privileged_root = 0", "\n  \"r.container\", # why\n"),
                &[("p.container", "User=900\nPodmanArgs=--init --privileged\n"), ("q.container", "User=root\n")],
                "VIOLATION: Quadlet 'p.container' carries --privileged but is in neither [security.privileged_quadlets].root nor .elevated\nVIOLATION: Quadlet 'q.container' runs as root (User=root) but is in neither [security.privileged_quadlets].root nor .elevated\nVIOLATION: privileged root count (1) exceeds max_privileged_root ceiling (0)\nVIOLATION: privileged Quadlet 'r.container' lacks required capability justification comment",
            ),
            (
                "root by default and by number, one under /etc",
                &one,
                &[("n.container", "User=0\n"), ("etc/containers/systemd/h.container", "[Container]\n")],
                "VIOLATION: Quadlet 'n.container' runs as root (User=0) but is in neither [security.privileged_quadlets].root nor .elevated\nVIOLATION: Quadlet 'h.container' runs as root (User=) but is in neither [security.privileged_quadlets].root nor .elevated",
            ),
            ("no reason", &policy("max_privileged_root = 1", "\n  \"r.container\",\n"), &[("r.container", "")], "VIOLATION: privileged Quadlet 'r.container' lacks required capability justification comment"),
            // A ceiling that is not a bare number does not count as declared.
            ("a ceiling with a comment", &policy("max_privileged_root = 1 # cap", justified), &[("r.container", "")], "VIOLATION: [security.privileged_quadlets].max_privileged_root is not declared"),
            ("the shipped list, a plain unit", &shipped, &[("x.container", "User=900\nAddDevice=\n")], "clean: Privileged Quadlets register minimal & justified (entries=*"),
            ("the shipped list, an elevated unit", &shipped, &[("mios-login-vote.container", "User=900\nNetwork=host\n")], "clean: Privileged Quadlets register minimal & justified (entries=*"),
            ("the shipped list, --privileged", &shipped, &[("x.container", "User=900\nGroup=900\nPodmanArgs=--privileged\n")], "VIOLATION: Quadlet 'x.container' carries --privileged but is in neither [security.privileged_quadlets].root nor .elevated"),
            ("the shipped list, a capability", &shipped, &[("x.container", "User=900\nAddCapability=CAP_SYS_ADMIN\n")], "VIOLATION: Quadlet 'x.container' carries AddCapability= but is in neither [security.privileged_quadlets].root nor .elevated"),
            ("the shipped list, Privileged=true", &shipped, &[("x.container", "User=900\nPrivileged = true\n")], "VIOLATION: Quadlet 'x.container' carries Privileged=true but is in neither [security.privileged_quadlets].root nor .elevated"),
            ("a nested list", "[security.privileged_quadlets]\nmax_privileged_root = 1\nelevated = [[\"e.container\"]]\n", &[("r.container", "")], "cannot run: usr/share/mios/mios.toml: elevated holds a nested array or table"),
            ("a list on one line", &policy("max_privileged_root = 0", "\"r.container\""), &[("r.container", "")], "cannot run: usr/share/mios/mios.toml: [security.privileged_quadlets].root cannot be read line by line *"),
            ("an entry commented out", &policy("max_privileged_root = 1", "\n  # \"r.container\", # needs uid 0\n"), &[("e.container", "")], "cannot run: usr/share/mios/mios.toml: [security.privileged_quadlets].root cannot be read line by line *"),
            ("no Quadlet", &one, &[], "cannot run: no .container file in usr/share/containers/systemd or etc/containers/systemd *"),
            ("no SSOT", "", &[("r.container", "")], "cannot run: VIOLATION: usr/share/mios/mios.toml not found under ROOT"),
        ];
        run(&[
            ("container-names", names),
            ("privileged-quadlets", privileged),
        ]);
    }

    #[test]
    fn a_port_has_one_movable_address_or_a_registered_reason() {
        let clean = "clean: 1 port(s): 1 addressed by [urls], 0 registered non-addressable";
        let clean_one_registered =
            "clean: 1 port(s): 0 addressed by [urls], 1 registered non-addressable";
        let unaddressed = "check_service_urls: port 'a' has no canonical [urls] address and is not in [urls].non_addressable -- state how it is addressed";
        let baked = "check_service_urls: x.y hardcodes :7 instead of ${MIOS_PORTS_A} -- an /etc/mios overlay cannot move a baked port, so the service can never be offloaded";
        let rows: &[Row] = &[
            (
                "an offset is no port, a register entry is trimmed, a rendered unit is left alone",
                "[ports]\na = 1\nb = 2\nstack_id = 0\n[ports.categories]\n[urls]\na = \"http://localhost:${MIOS_PORTS_A}\"\nnon_addressable = [\" b \", \"\", \"  \"]\n[units.x]\ny = \"http://localhost:1\"\n",
                &[],
                "clean: 2 port(s): 1 addressed by [urls], 1 registered non-addressable",
            ),
            ("one address for two ports", "[ports]\na = 1\nb = 2\n[urls]\nu = \"http://x:${MIOS_PORTS_A}/${MIOS_PORTS_B}\"\n", &[], "clean: 2 port(s): 2 addressed by [urls], 0 registered non-addressable"),
            ("an https address", "[ports]\na = 1\n[urls]\nu = \"https://localhost:${MIOS_PORTS_A}\"\n", &[], clean),
            ("a port in neither place", "[ports]\na = 1\n[urls]\n", &[], unaddressed),
            ("the retired spelling of a port", "[ports]\na = 1\n[urls]\nu = \"http://x:${MIOS_PORT_A}\"\n", &[], unaddressed),
            ("a literal port on another host", "[ports]\na = 1\n[urls]\nu = \"http://x:1\"\n", &[], unaddressed),
            ("a port in both places", "[ports]\na = 1\n[urls]\nu = \"http://x:${MIOS_PORTS_A}\"\nnon_addressable = [\"a\"]\n", &[], "check_service_urls: port 'a' has a [urls] entry AND sits in non_addressable -- two answers is the drift this gate exists to prevent"),
            ("a register entry without a port", "[ports]\na = 1\n[urls]\nnon_addressable = [\"a\", \"g\"]\n", &[], "check_service_urls: [urls].non_addressable names 'g', which is not a [ports] key -- a register entry must name a port that exists"),
            ("a register entry twice", "[ports]\na = 1\n[urls]\nnon_addressable = [\"a\", \"a\"]\n", &[], "check_service_urls: [urls].non_addressable lists a key twice: a"),
            ("a database address", "[ports]\na = 1\n[urls]\nd = \"postgresql://u@h/d\"\nnon_addressable = [\"a\"]\n", &[], "check_service_urls: [urls].d uses the postgresql scheme -- [urls] is the browser-openable surface, so an inter-service address belongs on the key its consumers already resolve"),
            ("an entry that is no URL", "[ports]\na = 1\n[urls]\nd = \"localhost:9\"\nnon_addressable = [\"a\"]\n", &[], "check_service_urls: [urls].d is not a URL: 'localhost:9'"),
            ("an entry that names the key of its address", "[ports]\na = 1\n[bootstrap]\nbootstrap_repo = \"https://h/r.git\"\n[urls]\nd = \"${MIOS_BOOTSTRAP_REPO_URL}\"\nnon_addressable = [\"a\"]\n", &[], clean_one_registered),
            ("an entry that names a key which is not set", "[ports]\na = 1\n[urls]\nd = \"${MIOS_BOOTSTRAP_REPO_URL}\"\nnon_addressable = [\"a\"]\n", &[], "check_service_urls: [urls].d is not a URL: '${MIOS_BOOTSTRAP_REPO_URL}'"),
            ("a baked port", "[ports]\na = 7\n[urls]\nnon_addressable = [\"a\"]\n[x]\ny = \"http://localhost:7/v1\"\n", &[], baked),
            ("a baked port on the loopback address", "[ports]\na = 7\n[urls]\nnon_addressable = [\"a\"]\n[x]\ny = \"http://127.0.0.1:7/crawl\"\n", &[], baked),
            ("a movable port", "[ports]\na = 7\n[urls]\nnon_addressable = [\"a\"]\n[x]\ny = \"http://localhost:${MIOS_PORTS_A}/v1\"\n", &[], clean_one_registered),
            ("somebody else's port", "[ports]\na = 7\n[urls]\nnon_addressable = [\"a\"]\n[x]\ny = \"http://localhost:9999/\"\n", &[], clean_one_registered),
            ("a port on another host", "[ports]\na = 7\n[urls]\nnon_addressable = [\"a\"]\n[x]\ny = \"http://h:7/v1\"\n", &[], clean_one_registered),
            (
                "every fault at once",
                "[ports]\na = 1\nb = 2\n[urls]\na = \"http://x:${MIOS_PORTS_A}\"\ndb = \"postgresql://h/d\"\nold = \"${MIOS_PORT_B}\"\nnon_addressable = [\"a\", \"g\", \"g\"]\n[x]\ny = [\"ws://127.0.0.1:2/\"]\n",
                &[],
                "check_service_urls: [urls].non_addressable lists a key twice: g\ncheck_service_urls: [urls].non_addressable names 'g', which is not a [ports] key -- a register entry must name a port that exists\ncheck_service_urls: port 'a' has a [urls] entry AND sits in non_addressable -- two answers is the drift this gate exists to prevent\ncheck_service_urls: port 'b' has no canonical [urls] address and is not in [urls].non_addressable -- state how it is addressed\ncheck_service_urls: [urls].db uses the postgresql scheme -- [urls] is the browser-openable surface, so an inter-service address belongs on the key its consumers already resolve\ncheck_service_urls: [urls].old is not a URL: '${MIOS_PORT_B}'\ncheck_service_urls: x.y.[0] hardcodes :2 instead of ${MIOS_PORTS_B} -- an /etc/mios overlay cannot move a baked port, so the service can never be offloaded",
            ),
            ("no port", "[urls]\n", &[], "check_service_urls: [ports] declares no numeric port -- the gate would pass vacuously over an empty set"),
            ("a broken SSOT", "ports = [", &[], "cannot run: ROOT/usr/share/mios/mios.toml: *"),
            ("no SSOT", "", &[], "cannot run: ROOT/usr/share/mios/mios.toml: *"),
        ];
        run(&[("service-urls", rows)]);
    }
}
