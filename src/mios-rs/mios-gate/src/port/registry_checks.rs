// AI-hint: SSOT registry checks: the Blade/guest plane boundary, gate-step parity of the two CI workflows, and projected artifacts claimed by a dotfiles surface.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{at, repr, ssot, text, text_lossy, toml_file, Check, Ctx};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[
    ("check-ci-workflow-parity", |ctx| {
        outcome(
            ci_workflow_parity(ctx),
            "both workflows carry every gate step",
        )
    }),
    ("check-plane-boundary", |ctx| {
        outcome(plane_boundary(ctx), "plane boundary: ok")
    }),
    ("check-projector-coverage", |ctx| {
        outcome(
            projector_coverage(ctx),
            "every projected artifact is on the registry and every demoted producer hands off",
        )
    }),
];
pub const TOOLS: &[super::Tool] = &[];

type Findings = Result<Vec<String>, String>;

fn outcome(found: Findings, summary: &str) -> Check {
    found.map_or_else(Check::cannot_run, |f| Check::of(f, summary))
}

/// The table under `key`, empty when absent.
fn table<'a>(parent: &'a Table, key: &str) -> Result<&'a Table, String> {
    static EMPTY: LazyLock<Table> = LazyLock::new(Table::new);
    match parent.get(key) {
        None => Ok(&EMPTY),
        Some(v) => v.as_table().ok_or(format!("{key} is not a table")),
    }
}

/// The table at `dotted`, which must be there.
fn section<'a>(doc: &'a Value, dotted: &str) -> Result<&'a Table, String> {
    at(doc, dotted)
        .and_then(Value::as_table)
        .ok_or(format!("mios.toml has no [{dotted}] table"))
}

fn string<'a>(parent: &'a Table, key: &str) -> Result<&'a str, String> {
    let value = parent.get(key).and_then(Value::as_str);
    value.ok_or(format!("{key} is not a string in mios.toml"))
}

/// The strings of the array under `key`, empty when absent.
fn list<'a>(parent: &'a Table, key: &str) -> Result<Vec<&'a str>, String> {
    let Some(value) = parent.get(key) else {
        return Ok(Vec::new());
    };
    let items = value.as_array().map(|a| a.iter().map(Value::as_str));
    items
        .and_then(Iterator::collect)
        .ok_or(format!("{key} is not a list of strings"))
}

/// Python's `needle in value`.
fn holds(value: Option<&Value>, needle: &str) -> Result<bool, String> {
    match value {
        None => Ok(false),
        Some(Value::Table(t)) => Ok(t.contains_key(needle)),
        Some(Value::Array(a)) => Ok(a.iter().any(|v| v.as_str() == Some(needle))),
        Some(Value::String(s)) => Ok(s.contains(needle)),
        Some(v) => Err(format!("{} cannot hold {needle}", repr(v))),
    }
}

/// Python's `repr()` of a value that may be absent.
fn shown(value: Option<&Value>) -> String {
    value.map_or("None".to_owned(), repr)
}

fn plane_boundary(ctx: &Ctx) -> Findings {
    let doc = match ctx.args.first() {
        Some(path) => toml_file(Path::new(path))?,
        None => ssot(&ctx.root)?,
    };
    let doc = doc.as_table().ok_or("mios.toml is not a table")?;
    let blade = table(doc, "blade")?;
    let mut out = capability_findings(blade)?;
    out.extend(hardware_role_findings(doc, blade, &ctx.root)?);
    Ok(out)
}

/// Every granted capability has a shape on a plane, and no guest archetype holds a Blade-plane one.
fn capability_findings(blade: &Table) -> Findings {
    let archetypes = table(blade, "archetypes")?;
    let shapes = table(blade, "role_shapes")?;
    let caps: BTreeMap<_, _> = table(blade, "capability_shapes")?.iter().collect();
    let plane = |shape: &Value| shapes.get(shape.as_str()?)?.get("plane")?.as_str();
    let mut granted = BTreeSet::new();
    for archetype in archetypes.keys() {
        granted.extend(list(archetypes, archetype)?.into_iter().map(str::to_owned));
    }
    let mut out = Vec::new();
    for cap in granted.iter().filter(|c| !caps.contains_key(c)) {
        out.push(format!(
            "capability {cap} is granted but has no shape in [blade.capability_shapes]"
        ));
    }
    for cap in caps.keys().filter(|c| !granted.contains(**c)) {
        out.push(format!(
            "capability {cap} has a shape but no archetype grants it (retire the entry)"
        ));
    }
    for (cap, shape) in &caps {
        if !matches!(plane(shape), Some("blade" | "guest")) {
            out.push(format!(
                "capability {cap} has shape {} with no plane in [blade.role_shapes]",
                repr(shape)
            ));
        }
    }
    for guest in list(table(blade, "plane_boundary")?, "guest_archetypes")? {
        if !archetypes.contains_key(guest) {
            out.push(format!(
                "guest archetype {guest} is not a key of [blade.archetypes]"
            ));
        }
        for cap in list(archetypes, guest)? {
            let shape = caps.get(&cap.to_owned());
            if let Some(shape) = shape.filter(|s| plane(s) == Some("blade")) {
                out.push(format!(
                    "guest-plane archetype {guest} claims Blade-plane capability {cap} (shape {})",
                    shape.as_str().unwrap_or_default()
                ));
            }
        }
    }
    Ok(out)
}

/// [blade.hardware_roles]: off on the default node kind, gated on the unit, never a guest's.
fn hardware_role_findings(doc: &Table, blade: &Table, root: &Path) -> Findings {
    let mut roles = BTreeMap::new();
    let declared = table(blade, "hardware_roles")?;
    for unit in declared.keys() {
        roles.insert(unit.as_str(), string(declared, unit)?);
    }
    let marker = blade.get("bare_metal_marker");
    let marker_path = marker.and_then(Value::as_str);
    let kind = blade.get("node_kind");
    let kind_name = kind.and_then(Value::as_str);
    let hosts_kind = |hosts| kind_name.map_or(Ok(false), |k| holds(hosts, k));
    let mut out = Vec::new();
    if !roles.is_empty() && !marker_path.is_some_and(|m| m.starts_with('/')) {
        out.push(format!(
            "[blade].bare_metal_marker {} is not an absolute path",
            shown(marker)
        ));
    }
    if !hosts_kind(blade.get("node_kinds"))? {
        out.push(format!(
            "[blade].node_kind {} is not a key of [blade.node_kinds]",
            shown(kind)
        ));
    }
    // Both must stand on the unit: the marker role-apply writes, and systemd's own check.
    let conditions = [
        format!(
            "ConditionPathExists={}",
            marker_path.map_or_else(|| shown(marker), str::to_owned)
        ),
        "ConditionVirtualization=no".to_owned(),
    ];
    for (unit, role) in &roles {
        let mut shape = None;
        for (name, body) in table(blade, "shapes")? {
            if body.is_table() && holds(body.get("roles"), role)? {
                shape = Some((name, body));
                break;
            }
        }
        match shape {
            None => out.push(format!(
                "hardware role {role} ({unit}) is in no [blade.shapes] roles list"
            )),
            Some((_, body)) if hosts_kind(body.get("hosts"))? => out.push(format!(
                "hardware role {role} ({unit}) is open to the default node kind {}: [blade].node_kind must default to a kind that hosts no hardware role",
                kind_name.unwrap_or_default()
            )),
            Some((name, _)) if !holds(table(blade, "shape_services")?.get(name), unit)? => out
                .push(format!(
                    "hardware-role unit {unit} is not in [blade.shape_services].{name}"
                )),
            Some(_) => {}
        }
        let mut files = matching(root, &format!("usr/lib/systemd/*/{unit}.service"))?;
        files.extend(matching(
            root,
            &format!("usr/share/containers/systemd/**/{unit}.container"),
        )?);
        if files.is_empty() && !holds(doc.get("units"), &format!("{unit}.service"))? {
            continue;
        }
        files.extend(matching(
            root,
            &format!("usr/lib/systemd/system/{unit}.service.d/*.conf"),
        )?);
        let mut lines = HashSet::new();
        for file in files {
            let body = text_lossy(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            lines.extend(body.split(['\n', '\r']).map(|l| l.trim().to_owned()));
        }
        for condition in conditions.iter().filter(|c| !lines.contains(*c)) {
            out.push(format!(
                "hardware-role unit {unit} (role {role}) lacks {condition}: it could start on a hosted node"
            ));
        }
    }
    let any_of = table(blade, "any_of")?;
    let mut needs = HashMap::new();
    for (unit, caps) in table(blade, "requires")?.iter().chain(any_of) {
        if let Some(role) = roles.get(unit.as_str()) {
            let caps = match caps {
                Value::Array(a) => a.as_slice(),
                Value::String(_) => std::slice::from_ref(caps),
                _ => return Err(format!("the capabilities of {unit} are not a list")),
            };
            // A unit in both tables is judged on its any_of entry.
            needs.insert(unit, (*role, caps));
        }
    }
    let archetypes = table(blade, "archetypes")?;
    for guest in list(table(blade, "plane_boundary")?, "guest_archetypes")? {
        let caps = list(archetypes, guest)?;
        let has = |v: &Value| v.as_str().is_some_and(|c| caps.contains(&c));
        let mut claimed: BTreeSet<&str> = roles.values().copied().collect();
        claimed.retain(|r| caps.contains(r));
        for (unit, (role, needed)) in &needs {
            let all = !needed.is_empty() && needed.iter().all(has);
            if all || (any_of.contains_key(*unit) && needed.iter().any(has)) {
                claimed.insert(role);
            }
        }
        for role in claimed {
            out.push(format!(
                "guest-plane archetype {guest} claims hardware role {role}"
            ));
        }
    }
    Ok(out)
}

/// Files below `root` matching `pattern`; wildcards pass over dotfiles.
fn matching(root: &Path, pattern: &str) -> Result<Vec<PathBuf>, String> {
    let base = root.to_str().ok_or("the tree's path is not UTF-8")?;
    let options = glob::MatchOptions {
        require_literal_leading_dot: true,
        ..glob::MatchOptions::default()
    };
    glob::glob_with(
        &format!("{}/{pattern}", glob::Pattern::escape(base)),
        options,
    )
    .map_err(|e| format!("{pattern}: {e}"))?
    .collect::<Result<_, _>>()
    .map_err(|e| e.to_string())
}

fn ci_workflow_parity(ctx: &Ctx) -> Findings {
    let root = ctx.args.first().map_or(ctx.root.as_path(), Path::new);
    let doc = ssot(root)?;
    let parity = section(&doc, "ci.parity")?;
    let gate = section(&doc, "ci.parity.steps")?;
    if gate.is_empty() {
        return Err("[ci.parity.steps] names no gate step, so nothing was compared".into());
    }
    let mut out = Vec::new();
    for label in ["github", "forgejo"] {
        let workflow = string(parity, label)?;
        let path = root.join(workflow);
        if !path.is_file() {
            out.push(format!("{workflow}: workflow missing"));
            continue;
        }
        let have = steps(&text(&path)?)?;
        for step in gate.keys() {
            let marker = string(gate, step)?;
            match have.get(step) {
                None => out.push(format!("{workflow}: gate step missing: {step}")),
                Some(body) if !body.contains(marker) => out.push(format!(
                    "{workflow}: gate step '{step}' no longer runs '{marker}'"
                )),
                Some(_) => {}
            }
        }
    }
    Ok(out)
}

/// Step name to the text of its block, read off `- name:` lines; the first of a name wins.
fn steps(workflow: &str) -> Result<HashMap<String, String>, String> {
    let named = Regex::new(r"^(\s*)- name:\s*(.+?)\s*$").map_err(|e| e.to_string())?;
    let workflow = workflow.replace("\r\n", "\n");
    let mut out = HashMap::new();
    let mut open: Option<(String, usize, Vec<&str>)> = None;
    for line in workflow.lines().flat_map(|l| l.split(is_line_break)) {
        if let Some(m) = named.captures(line) {
            let next = (m[2].trim_matches(['\'', '"']).to_owned(), m[1].len());
            if let Some((name, _, body)) = open.replace((next.0, next.1, Vec::new())) {
                out.entry(name).or_insert(body.join("\n"));
            }
            continue;
        }
        let bare = line.trim_start();
        let ends = |indent| {
            !bare.is_empty() && line.len() - bare.len() < indent + 2 && !bare.starts_with('#')
        };
        if let Some((name, _, body)) = open.take_if(|(_, indent, _)| ends(*indent)) {
            out.entry(name).or_insert(body.join("\n"));
        } else if let Some((_, _, body)) = &mut open {
            body.push(line);
        }
    }
    if let Some((name, _, body)) = open {
        out.entry(name).or_insert(body.join("\n"));
    }
    Ok(out)
}

/// The characters `str.splitlines` breaks at.
fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn projector_coverage(ctx: &Ctx) -> Findings {
    let doc = ssot(&ctx.root)?;
    let coverage = section(&doc, "projector_coverage")?;
    let token = string(coverage, "handoff_token")?;
    let excused = table(coverage, "pending")?;
    let reason = |path: &str| {
        excused.get(path).map(|v| {
            let text = v.as_str().map(str::to_owned);
            text.unwrap_or_else(|| repr(v))
        })
    };
    for key in ["artifacts", "producers"] {
        if !coverage.contains_key(key) {
            return Err(format!("[projector_coverage] has no {key}"));
        }
    }
    let dotfiles = table(
        doc.as_table().ok_or("mios.toml is not a table")?,
        "dotfiles",
    )?;
    let targets: Vec<_> = table(dotfiles, "registry")?
        .values()
        .filter(|surface| surface.is_table())
        .map(|surface| surface.get("target").and_then(Value::as_str))
        .map(|target| target.unwrap_or_default().trim_matches('/'))
        .collect();
    let mut out = Vec::new();
    for artifact in list(coverage, "artifacts")? {
        let path = artifact.trim_matches('/');
        let below = format!("{path}/");
        let claimed = targets.iter().any(|t| *t == path || t.starts_with(&below));
        match (claimed, reason(artifact)) {
            (true, Some(why)) => out.push(format!("{artifact}: now claimed by a registry surface -- drop it from [projector_coverage.pending] ({why})")),
            (false, None) => out.push(format!("{artifact}: no [dotfiles.registry.*] surface claims this projected artifact")),
            _ => {}
        }
    }
    for producer in list(coverage, "producers")? {
        let path = ctx.root.join(producer);
        let handed = match text_lossy(&path) {
            Ok(body) => body.contains(token),
            // A deleted producer renders nothing standalone.
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                continue
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        match (handed, reason(producer)) {
            (true, Some(why)) => out.push(format!("{producer}: now hands off to `{token}` -- drop it from [projector_coverage.pending] ({why})")),
            (false, None) => out.push(format!("{producer}: renders standalone; it must hand off to `{token}`")),
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::registrations::fixture::*;
    use crate::port::support::SSOT;

    /// The three checks read one SSOT, so one clean tree serves them all.
    const CLEAN: &str = r#"
[blade]
node_kind = "node"
bare_metal_marker = "/etc/mios/bare"
[blade.node_kinds]
blade = "metal"
node = "guest"
[blade.archetypes]
hybrid = ["gpu", "web"]
headless = ["web"]
[blade.role_shapes.metal]
plane = "blade"
[blade.role_shapes.hosted]
plane = "guest"
[blade.capability_shapes]
gpu = "metal"
web = "hosted"
[blade.plane_boundary]
guest_archetypes = ["headless"]
[blade.shapes.each]
hosts = ["blade"]
roles = ["radio"]
[blade.shape_services]
each = ["ap"]
[blade.hardware_roles]
ap = "radio"
[ci.parity]
github = "g.yml"
forgejo = "f.yml"
[ci.parity.steps]
"Lint" = "run lint"
"Unit" = "run unit"
[projector_coverage]
handoff_token = "engine"
artifacts = ["etc/a", "etc/b"]
producers = ["p.sh", "q.sh", "gone.sh"]
[projector_coverage.pending]
"etc/b" = "later"
"q.sh" = "soon"
[dotfiles.registry]
note = "no surface"
[dotfiles.registry.a]
target = "/etc/a/file"
[dotfiles.registry.b]
source = "x"
"#;
    const WORKFLOW: &str = "steps:\n  - name: 'Lint'\n    run: |\n# note\n\n      run lint\n  - name: Unit\n    run: run unit\n";
    const UNIT: &str = "usr/lib/systemd/system/ap.service";
    const DROPIN: &str = "usr/lib/systemd/system/ap.service.d/50-role.conf";
    const PLANE: &str = "check-plane-boundary";
    const PARITY: &str = "check-ci-workflow-parity";
    const COVERAGE: &str = "check-projector-coverage";
    const PLANE_OK: &str = "ok: plane boundary: ok";
    const PARITY_OK: &str = "ok: both workflows carry every gate step";
    const COVERAGE_OK: &str =
        "ok: every projected artifact is on the registry and every demoted producer hands off";
    const NO_MARKER: &str = "hardware-role unit ap (role radio) lacks ConditionPathExists=/etc/mios/bare: it could start on a hosted node";
    const NO_VIRT: &str = "hardware-role unit ap (role radio) lacks ConditionVirtualization=no: it could start on a hosted node";
    const CLAIMS_RADIO: &str = "guest-plane archetype headless claims hardware role radio";

    /// Name, the check with its operand below the tree, the planted changes and what it says.
    type Row = (
        &'static str,
        &'static str,
        &'static [Edit<'static>],
        &'static [&'static str],
    );

    const ROWS: &[Row] = &[
        // The Blade/guest plane boundary.
        ("a gated hardware unit", PLANE, &[], &[PLANE_OK]),
        (
            "a guest with a Blade capability",
            PLANE,
            &[Swap(SSOT, "headless = [\"web\"]", "headless = [\"web\", \"gpu\"]")],
            &["guest-plane archetype headless claims Blade-plane capability gpu (shape metal)"],
        ),
        (
            "another SSOT as operand",
            "check-plane-boundary other.toml",
            &[Put("other.toml", "[blade]\nnode_kind = \"node\"\n[blade.node_kinds]\nnode = 1\n[blade.archetypes]\nx = [\"y\"]\n")],
            &["capability y is granted but has no shape in [blade.capability_shapes]"],
        ),
        (
            "a granted capability without a shape",
            PLANE,
            &[Swap(SSOT, "web = \"hosted\"\n", "")],
            &["capability web is granted but has no shape in [blade.capability_shapes]"],
        ),
        (
            "a shape nothing grants",
            PLANE,
            &[Swap(SSOT, "web = \"hosted\"", "web = \"hosted\"\nradio = \"metal\"")],
            &["capability radio has a shape but no archetype grants it (retire the entry)"],
        ),
        (
            "shapes on no plane",
            PLANE,
            &[
                Swap(SSOT, "web = \"hosted\"", "web = \"unknown\""),
                Swap(SSOT, "plane = \"blade\"", "plane = \"moon\""),
            ],
            &[
                "capability gpu has shape 'metal' with no plane in [blade.role_shapes]",
                "capability web has shape 'unknown' with no plane in [blade.role_shapes]",
            ],
        ),
        (
            "a guest archetype that is none",
            PLANE,
            &[Swap(SSOT, "= [\"headless\"]", "= [\"headles\"]")],
            &["guest archetype headles is not a key of [blade.archetypes]"],
        ),
        (
            "a relative bare-metal marker",
            PLANE,
            &[Swap(SSOT, "\"/etc/mios/bare\"", "\"bare\"")],
            &[
                "[blade].bare_metal_marker 'bare' is not an absolute path",
                "hardware-role unit ap (role radio) lacks ConditionPathExists=bare: it could start on a hosted node",
            ],
        ),
        (
            "no bare-metal marker and an unknown node kind",
            PLANE,
            &[Swap(SSOT, "node_kind = \"node\"\nbare_metal_marker = \"/etc/mios/bare\"", "node_kind = \"pod\"")],
            &[
                "[blade].bare_metal_marker None is not an absolute path",
                "[blade].node_kind 'pod' is not a key of [blade.node_kinds]",
                "hardware-role unit ap (role radio) lacks ConditionPathExists=None: it could start on a hosted node",
            ],
        ),
        (
            "a default node kind that hosts a hardware role",
            PLANE,
            &[Swap(SSOT, "node_kind = \"node\"", "node_kind = \"blade\"")],
            &["hardware role radio (ap) is open to the default node kind blade: [blade].node_kind must default to a kind that hosts no hardware role"],
        ),
        (
            "a hardware role in no shape",
            PLANE,
            &[Swap(SSOT, "roles = [\"radio\"]", "roles = []")],
            &["hardware role radio (ap) is in no [blade.shapes] roles list"],
        ),
        (
            "a hardware unit its shape does not serve",
            PLANE,
            &[Swap(SSOT, "each = [\"ap\"]", "each = []")],
            &["hardware-role unit ap is not in [blade.shape_services].each"],
        ),
        (
            "a condition on the hardware unit itself",
            PLANE,
            &[Del(DROPIN), Put(UNIT, "[Unit]\nConditionVirtualization=no\n")],
            &[NO_MARKER],
        ),
        ("a hardware unit without its drop-in", PLANE, &[Del(DROPIN)], &[NO_MARKER, NO_VIRT]),
        (
            "a hardware unit a virtual machine could start",
            PLANE,
            &[Swap(DROPIN, "ConditionVirtualization=no\n", "")],
            &[NO_VIRT],
        ),
        (
            "a drop-in that waits for another marker",
            PLANE,
            &[Swap(DROPIN, "/etc/mios/bare", "/etc/mios/other")],
            &[NO_MARKER],
        ),
        (
            "a hardware unit that is a container",
            PLANE,
            &[
                Del("usr/lib/systemd/system"),
                Put("usr/share/containers/systemd/net/ap.container", "[Unit]\n ConditionVirtualization=no \n"),
            ],
            &[NO_MARKER],
        ),
        (
            "a hardware unit only the SSOT declares",
            PLANE,
            &[
                Del("usr/lib/systemd/system"),
                Swap(SSOT, "[ci.parity]", "[units.\"ap.service\"]\n[ci.parity]"),
            ],
            &[NO_MARKER, NO_VIRT],
        ),
        ("a hardware unit this tree does not ship", PLANE, &[Del("usr/lib/systemd/system")], &[PLANE_OK]),
        (
            "a guest with a hardware role by name",
            PLANE,
            &[
                Swap(SSOT, "headless = [\"web\"]", "headless = [\"web\", \"radio\"]"),
                Swap(SSOT, "web = \"hosted\"", "web = \"hosted\"\nradio = \"hosted\""),
            ],
            &[CLAIMS_RADIO],
        ),
        (
            "a guest with all a hardware unit requires",
            PLANE,
            &[Swap(SSOT, "[blade.shapes.each]", "[blade.requires]\nap = [\"web\"]\n[blade.shapes.each]")],
            &[CLAIMS_RADIO],
        ),
        (
            "a guest with part of what a hardware unit requires",
            PLANE,
            &[Swap(SSOT, "[blade.shapes.each]", "[blade.requires]\nap = [\"web\", \"gpu\"]\n[blade.shapes.each]")],
            &[PLANE_OK],
        ),
        (
            "a guest with one alternative of a hardware unit",
            PLANE,
            &[Swap(SSOT, "[blade.shapes.each]", "[blade.any_of]\nap = [\"gpu\", \"web\"]\n[blade.shapes.each]")],
            &[CLAIMS_RADIO],
        ),
        (
            "every plane at once",
            PLANE,
            &[
                Swap(SSOT, "node_kind = \"node\"", "node_kind = \"blade\""),
                Swap(SSOT, "headless = [\"web\"]", "headless = [\"web\", \"gpu\", \"tpu\"]"),
                Swap(SSOT, "[blade.shapes.each]", "[blade.any_of]\nap = \"web\"\n[blade.shapes.each]"),
                Swap(DROPIN, "ConditionPathExists=/etc/mios/bare\n", ""),
            ],
            &[
                "capability tpu is granted but has no shape in [blade.capability_shapes]",
                "guest-plane archetype headless claims Blade-plane capability gpu (shape metal)",
                "hardware role radio (ap) is open to the default node kind blade: [blade].node_kind must default to a kind that hosts no hardware role",
                NO_MARKER,
                CLAIMS_RADIO,
            ],
        ),
        (
            "capabilities that are no list",
            PLANE,
            &[Swap(SSOT, "headless = [\"web\"]", "headless = \"web\"")],
            &["cannot run: headless is not a list of strings"],
        ),
        ("planes without an SSOT", PLANE, &[Del(SSOT)], &["cannot run: ROOT/usr/share/mios/mios.toml: No such file*"]),
        ("planes in an empty SSOT", PLANE, &[Put(SSOT, "")], &["[blade].node_kind None is not a key of [blade.node_kinds]"]),
        // The gate steps of the two workflows.
        ("workflows with the same steps", PARITY, &[], &[PARITY_OK]),
        ("another root as operand", "check-ci-workflow-parity sub", &[], &["cannot run: ROOT/sub/usr/share/mios/mios.toml: No such file*"]),
        (
            "a renamed step",
            PARITY,
            &[Swap("f.yml", "- name: Unit", "- name: Units")],
            &["f.yml: gate step missing: Unit"],
        ),
        (
            "a hollowed step",
            PARITY,
            &[Swap("g.yml", "run: run unit", "run: true")],
            &["g.yml: gate step 'Unit' no longer runs 'run unit'"],
        ),
        (
            "a marker that moved to an unnamed step",
            PARITY,
            &[Swap("g.yml", "      run lint\n", "  - uses: x\n    with: run lint\n")],
            &["g.yml: gate step 'Lint' no longer runs 'run lint'"],
        ),
        (
            "a repeated name whose first step runs the marker",
            PARITY,
            &[Swap("g.yml", "  - name: Unit", "  - name: Lint\n    run: x\n  - name: Unit")],
            &[PARITY_OK],
        ),
        (
            "a repeated name whose second step runs the marker",
            PARITY,
            &[Swap("g.yml", "  - name: 'Lint'", "  - name: \"Lint\"\n    run: x\n  - name: Lint")],
            &["g.yml: gate step 'Lint' no longer runs 'run lint'"],
        ),
        ("a workflow that is gone", PARITY, &[Del("f.yml")], &["f.yml: workflow missing"]),
        (
            "no gate step declared",
            PARITY,
            &[Swap(SSOT, "\"Lint\" = \"run lint\"\n\"Unit\" = \"run unit\"\n", "")],
            &["cannot run: [ci.parity.steps] names no gate step, so nothing was compared"],
        ),
        ("workflows without an SSOT", PARITY, &[Del(SSOT)], &["cannot run: ROOT/usr/share/mios/mios.toml: No such file*"]),
        ("workflows in an empty SSOT", PARITY, &[Put(SSOT, "")], &["cannot run: mios.toml has no [ci.parity] table"]),
        // Projected artifacts and their producers.
        ("claimed artifacts and producers that hand off", COVERAGE, &[], &[COVERAGE_OK]),
        (
            "an artifact nothing claims",
            COVERAGE,
            &[Swap(SSOT, "\"/etc/a/file\"", "\"/etc/ab/file\"")],
            &["etc/a: no [dotfiles.registry.*] surface claims this projected artifact"],
        ),
        (
            "a pending artifact that is claimed",
            COVERAGE,
            &[Swap(SSOT, "source = \"x\"", "target = \"/etc/b/\"")],
            &["etc/b: now claimed by a registry surface -- drop it from [projector_coverage.pending] (later)"],
        ),
        (
            "a producer that renders standalone",
            COVERAGE,
            &[Put("p.sh", "cat > conf <<EOF\nEOF\n")],
            &["p.sh: renders standalone; it must hand off to `engine`"],
        ),
        (
            "a pending producer that hands off",
            COVERAGE,
            &[Put("q.sh", "exec engine\n")],
            &["q.sh: now hands off to `engine` -- drop it from [projector_coverage.pending] (soon)"],
        ),
        (
            "a producer that cannot be read",
            COVERAGE,
            &[Del("p.sh"), Put("p.sh/x", "")],
            &["cannot run: ROOT/p.sh: Is a directory (os error 21)"],
        ),
        (
            "no list of producers",
            COVERAGE,
            &[Swap(SSOT, "producers = [\"p.sh\", \"q.sh\", \"gone.sh\"]\n", "")],
            &["cannot run: [projector_coverage] has no producers"],
        ),
        (
            "no list of artifacts",
            COVERAGE,
            &[Swap(SSOT, "artifacts = [\"etc/a\", \"etc/b\"]\n", "")],
            &["cannot run: [projector_coverage] has no artifacts"],
        ),
        ("artifacts without an SSOT", COVERAGE, &[Del(SSOT)], &["cannot run: ROOT/usr/share/mios/mios.toml: No such file*"]),
        ("artifacts in an empty SSOT", COVERAGE, &[Put(SSOT, "")], &["cannot run: mios.toml has no [projector_coverage] table"]),
    ];

    #[test]
    fn each_registry_check_names_every_breach() {
        let conditions = "[Unit]\nConditionPathExists=/etc/mios/bare\nConditionVirtualization=no\n";
        let mut table = Rows::default();
        for (name, command, edits, want) in ROWS {
            let tmp = tree(&[
                (SSOT, CLEAN),
                (UNIT, "[Unit]\n"),
                (DROPIN, conditions),
                ("g.yml", WORKFLOW),
                ("f.yml", WORKFLOW),
                ("p.sh", "exec engine\n"),
                ("q.sh", "echo\n"),
            ]);
            let root = tmp.path();
            plant(root, edits);
            let mut words = command.split(' ');
            let named = words.next().unwrap();
            let check = CHECKS.iter().find(|c| c.0 == named).unwrap().1(&Ctx {
                root: root.to_owned(),
                args: words
                    .map(|operand| root.join(operand).to_str().unwrap().to_owned())
                    .collect(),
            });
            table.row(name, &said(check, root), want);
        }
        table.done();
    }
}
