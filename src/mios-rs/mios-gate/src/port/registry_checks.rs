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
    use crate::port::support::SSOT;

    fn run(name: &str, files: &[(&str, &str)]) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        for (path, body) in files {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let check = CHECKS.iter().find(|c| c.0 == name).unwrap();
        check.1(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        })
    }

    fn clean(check: &Check) -> bool {
        check.findings.is_empty() && check.cannot_run.is_none()
    }

    const BLADE: &str = r#"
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
"#;
    const UNIT: &str = "usr/lib/systemd/system/ap.service";
    const DROPIN: &str = "usr/lib/systemd/system/ap.service.d/50-role.conf";

    #[test]
    fn plane_boundary_passes_a_gated_hardware_unit() {
        let conditions = "[Unit]\nConditionPathExists=/etc/mios/bare\nConditionVirtualization=no\n";
        let files = [(SSOT, BLADE), (UNIT, "[Unit]\n"), (DROPIN, conditions)];
        assert!(clean(&run("check-plane-boundary", &files)));
    }

    #[test]
    fn plane_boundary_names_every_breach() {
        let broken = BLADE
            .replace(r#"node_kind = "node""#, r#"node_kind = "blade""#)
            .replace(
                r#"headless = ["web"]"#,
                r#"headless = ["web", "gpu", "tpu"]"#,
            )
            .replace("web = \"hosted\"", "web = \"hosted\"\nfan = \"lost\"")
            .replace(
                "[blade.shapes.each]",
                "[blade.any_of]\nap = [\"web\", \"x\"]\n[blade.shapes.each]",
            );
        let files = [
            (SSOT, broken.as_str()),
            (UNIT, "[Unit]\nConditionVirtualization=no\n"),
        ];
        assert_eq!(
            run("check-plane-boundary", &files).findings,
            [
                "capability tpu is granted but has no shape in [blade.capability_shapes]",
                "capability fan has a shape but no archetype grants it (retire the entry)",
                "capability fan has shape 'lost' with no plane in [blade.role_shapes]",
                "guest-plane archetype headless claims Blade-plane capability gpu (shape metal)",
                "hardware role radio (ap) is open to the default node kind blade: [blade].node_kind must default to a kind that hosts no hardware role",
                "hardware-role unit ap (role radio) lacks ConditionPathExists=/etc/mios/bare: it could start on a hosted node",
                "guest-plane archetype headless claims hardware role radio",
            ]
        );
    }

    const PARITY: &str = "[ci.parity]\ngithub = \"g.yml\"\nforgejo = \"f.yml\"\n[ci.parity.steps]\n\"Lint\" = \"run lint\"\n\"Unit\" = \"run unit\"\n";
    const WORKFLOW: &str = "steps:\n  - name: 'Lint'\n    run: |\n# note\n      run lint\n  - name: Unit\n    run: run unit\n";

    #[test]
    fn workflows_with_the_same_steps_agree() {
        let files = [(SSOT, PARITY), ("g.yml", WORKFLOW), ("f.yml", WORKFLOW)];
        assert!(clean(&run("check-ci-workflow-parity", &files)));
    }

    #[test]
    fn a_step_block_is_its_lines_and_the_first_of_a_name_wins() {
        let found = steps("- name: A\n  x: 1\n\n  y: 2\n- name: 'A'\n  z: 3\n").unwrap();
        assert_eq!(found["A"], "  x: 1\n\n  y: 2");
    }

    #[test]
    fn a_renamed_step_a_lost_marker_and_a_missing_workflow_are_named() {
        let broken = WORKFLOW
            .replace("- name: Unit", "- name: Units")
            .replace("      run lint\n", "  - uses: x\n    with: run lint\n");
        let files = [(SSOT, PARITY), ("g.yml", broken.as_str())];
        assert_eq!(
            run("check-ci-workflow-parity", &files).findings,
            [
                "g.yml: gate step 'Lint' no longer runs 'run lint'",
                "g.yml: gate step missing: Unit",
                "f.yml: workflow missing",
            ]
        );
    }

    const COVERAGE: &str = "[projector_coverage]\nhandoff_token = \"engine\"\nartifacts = [\"etc/a\", \"etc/b\"]\nproducers = [\"p.sh\", \"q.sh\", \"gone.sh\"]\n[projector_coverage.pending]\n\"etc/b\" = \"later\"\n\"q.sh\" = \"soon\"\n[dotfiles.registry.a]\ntarget = \"/etc/a/file\"\n";

    #[test]
    fn claimed_artifacts_and_handed_off_producers_pass() {
        let files = [
            (SSOT, COVERAGE),
            ("p.sh", "exec engine\n"),
            ("q.sh", "echo\n"),
        ];
        assert!(clean(&run("check-projector-coverage", &files)));
    }

    #[test]
    fn unclaimed_standalone_and_stale_pending_entries_are_named() {
        let broken = COVERAGE.replace("/etc/a/file", "/etc/b");
        let files = [
            (SSOT, broken.as_str()),
            ("p.sh", "echo\n"),
            ("q.sh", "exec engine\n"),
        ];
        assert_eq!(
            run("check-projector-coverage", &files).findings,
            [
                "etc/a: no [dotfiles.registry.*] surface claims this projected artifact",
                "etc/b: now claimed by a registry surface -- drop it from [projector_coverage.pending] (later)",
                "p.sh: renders standalone; it must hand off to `engine`",
                "q.sh: now hands off to `engine` -- drop it from [projector_coverage.pending] (soon)",
            ]
        );
    }

    #[test]
    fn a_tree_without_its_subject_is_never_clean() {
        for (name, _) in CHECKS {
            assert!(!clean(&run(name, &[])), "{name}: no SSOT");
            assert!(!clean(&run(name, &[(SSOT, "")])), "{name}: empty SSOT");
        }
    }
}
