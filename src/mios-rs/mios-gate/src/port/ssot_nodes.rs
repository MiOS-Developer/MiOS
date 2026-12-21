// AI-hint: Checks the SSOT's machine declarations: every node in the fan-out pool is a distinct, movable, budgeted lane, and every configuration unsafe on more than one Blade is fixed or registered.
// AI-related: usr/share/mios/mios.toml, usr/share/containers/systemd/mios-k3s.container, usr/lib/systemd/system, usr/libexec/mios
use super::support::{at, present, repr, ssot, text_lossy, Check, Ctx};
use regex::Regex;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use toml::Value;

pub const CHECKS: &[super::Named] = &[("node-pool", node_pool), ("fleet-safety", fleet_safety)];
pub const TOOLS: &[super::Tool] = &[];

/// Python's `str(value)`.
fn string(value: &Value) -> String {
    value.as_str().map_or_else(|| repr(value), str::to_owned)
}

/// Python's `str(table.get(key) or "")`.
fn field(table: &Value, key: &str) -> String {
    let falsy = |v: &Value| match v {
        Value::Boolean(b) => !b,
        Value::Integer(i) => *i == 0,
        Value::Float(f) => *f == 0.0,
        Value::Array(a) => a.is_empty(),
        Value::Table(t) => t.is_empty(),
        _ => false,
    };
    table
        .get(key)
        .filter(|v| !falsy(v))
        .map_or_else(String::new, string)
}

struct Node<'a> {
    name: &'a str,
    /// Empty when the node is declared inert.
    endpoint: String,
    model: String,
    lane: String,
    blade: String,
}

/// Every declared compute node, by name.
fn nodes(data: &Value) -> Vec<Node<'_>> {
    let table = data.get("nodes").and_then(Value::as_table);
    let mut nodes: Vec<_> = table
        .into_iter()
        .flatten()
        .filter(|(_, cfg)| cfg.is_table())
        .map(|(name, cfg)| Node {
            name,
            endpoint: field(cfg, "endpoint").trim_end_matches('/').to_owned(),
            model: field(cfg, "model"),
            lane: field(cfg, "lane"),
            blade: field(cfg, "blade").trim().to_owned(),
        })
        .collect();
    nodes.sort_by_key(|n| n.name);
    nodes
}

/// The lanes the scheduler budgets; `_default` and its like are settings, not lanes.
fn lane_vocabulary(data: &Value) -> BTreeSet<String> {
    let raw = data.get("dispatch").map(|d| field(d, "lane_priority"));
    raw.unwrap_or_default()
        .split(',')
        .filter_map(|part| part.split(':').next())
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.starts_with('_'))
        .map(str::to_owned)
        .collect()
}

fn join<S: AsRef<str>>(items: impl IntoIterator<Item = S>, sep: &str) -> String {
    let items: Vec<S> = items.into_iter().collect();
    let items: Vec<&str> = items.iter().map(S::as_ref).collect();
    items.join(sep)
}

fn node_pool(ctx: &Ctx) -> Check {
    let data = match ssot(&ctx.root) {
        Ok(data) => data,
        Err(e) => return Check::cannot_run(format!("cannot read {e}")),
    };
    let baked_port = match Regex::new(r"://(?:localhost|127\.0\.0\.1):(\d+)") {
        Ok(re) => re,
        Err(e) => return Check::cannot_run(e.to_string()),
    };
    let nodes = nodes(&data);
    if nodes.is_empty() {
        return Check::of(
            vec!["[nodes] declares no compute node -- the gate would pass vacuously over an empty pool".into()],
            "",
        );
    }
    let mut findings = Vec::new();

    let mut seen = BTreeMap::new();
    let mut by_endpoint: BTreeMap<&str, Vec<&Node>> = BTreeMap::new();
    for n in nodes.iter().filter(|n| !n.endpoint.is_empty()) {
        by_endpoint.entry(&n.endpoint).or_default().push(n);
        let first = *seen
            .entry((&n.endpoint, &n.model, &n.lane))
            .or_insert(n.name);
        if first != n.name {
            findings.push(format!(
                "[nodes].{} duplicates [nodes].{first} exactly ({}) -- the fan-out counts one backend as two lanes",
                n.name, n.endpoint
            ));
        }
    }

    // The lane is the semaphore bucket, so two lanes on one endpoint would split its budget.
    for (endpoint, sharing) in &by_endpoint {
        let lanes: BTreeSet<_> = sharing.iter().map(|n| &n.lane).collect();
        if lanes.len() > 1 {
            findings.push(format!(
                "endpoint {endpoint} is declared as {} by {} -- one endpoint, one lane",
                join(lanes, "/"),
                join(sharing.iter().map(|n| n.name), ", ")
            ));
        }
    }

    let vocabulary = lane_vocabulary(&data);
    if vocabulary.is_empty() {
        findings.push(
            "[dispatch].lane_priority declares no lanes -- the gate would pass vacuously".into(),
        );
    } else {
        for n in &nodes {
            let lane = n.lane.trim();
            if !lane.is_empty() && !vocabulary.contains(lane) {
                findings.push(format!(
                    "[nodes].{} declares lane '{lane}', which [dispatch].lane_priority does not budget (legal: {})",
                    n.name,
                    join(&vocabulary, ", ")
                ));
            }
        }
    }

    // A node without a blade belongs to the local one, named by [identity].hostname.
    let blades = data.get("blades");
    for n in &nodes {
        if !n.blade.is_empty() && blades.and_then(|b| b.get(&n.blade)).is_none() {
            findings.push(format!(
                "[nodes].{} names blade '{}', which [blades] does not declare",
                n.name, n.blade
            ));
        }
    }

    for n in &nodes {
        for port in baked_port.captures_iter(&n.endpoint) {
            findings.push(format!(
                "[nodes].{} bakes port {} into its endpoint -- an /etc/mios overlay cannot move it, so the node can never be offloaded",
                n.name, &port[1]
            ));
        }
    }

    let summary = format!(
        "{} node(s) over {} distinct endpoint(s); lanes {}; {} declared inert",
        nodes.len(),
        by_endpoint.len(),
        join(&vocabulary, "/"),
        nodes.iter().filter(|n| n.endpoint.is_empty()).count()
    );
    Check::of(findings, summary)
}

/// Python's `isinstance(value, int)`, which a boolean also satisfies.
fn integer(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .as_integer()
        .or_else(|| value.as_bool().map(i64::from))
}

/// Capabilities, written as one string, a list or the keys of a table.
fn capabilities(value: &Value) -> Result<BTreeSet<String>, String> {
    let listed: Vec<String> = match value {
        Value::String(one) => vec![one.clone()],
        Value::Array(items) => items.iter().map(string).collect(),
        Value::Table(named) => named.keys().cloned().collect(),
        other => return Err(format!("{} is not a list of capabilities", repr(other))),
    };
    Ok(listed.iter().map(|c| c.trim().to_owned()).collect())
}

/// `[blade].key` as a table: empty when absent, an error when either is something else.
fn blade_table(data: &Value, key: &str) -> Result<toml::Table, String> {
    let Some(blade) = data.get("blade") else {
        return Ok(toml::Table::new());
    };
    let blade = blade.as_table().ok_or("[blade] is not a table")?;
    match blade.get(key) {
        None => Ok(toml::Table::new()),
        Some(Value::Table(t)) => Ok(t.clone()),
        Some(_) => Err(format!("[blade.{key}] is not a table")),
    }
}

/// Lines where Python's `str.splitlines` breaks them.
fn lines(body: &str) -> Vec<String> {
    body.replace("\r\n", "\n")
        .split(
            |c| matches!(c, '\n'..='\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'),
        )
        .map(str::to_owned)
        .collect()
}

fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

/// What reproduces a hazard in this tree, if anything does; an error when that cannot be told.
type Detector = fn(&Value, &Path) -> Result<Option<String>, String>;

const DETECTORS: [(&str, Detector); 2] = [
    ("k3s-multi-server", k3s_multi_server),
    ("pacemaker-unfenced", pacemaker_unfenced),
];

/// Several archetypes can stand up a k3s control plane and the unit has no join path.
fn k3s_multi_server(data: &Value, root: &Path) -> Result<Option<String>, String> {
    let requires = blade_table(data, "requires")?;
    let archetypes = blade_table(data, "archetypes")?;
    let Some(required) = requires.get("mios-k3s").map(capabilities).transpose()? else {
        return Ok(None);
    };
    if required.iter().all(String::is_empty) {
        return Ok(None);
    }
    let mut grantors = BTreeSet::new();
    for (name, granted) in &archetypes {
        if required.is_subset(&capabilities(granted)?) {
            grantors.insert(name);
        }
    }
    let unit = root.join("usr/share/containers/systemd/mios-k3s.container");
    if grantors.len() < 2 {
        return Ok(None);
    }
    let body = text_lossy(&unit).map_err(|e| format!("cannot read {}: {e}", unit.display()))?;
    let server = Regex::new(r"^Exec=server\b").map_err(|e| e.to_string())?;
    let code: Vec<_> = lines(&body)
        .into_iter()
        .filter(|l| !is_comment(l))
        .collect();
    // Without Exec=server the image starts k3s itself; with K3S_URL the peers join one another.
    if !code.iter().any(|l| server.is_match(l)) || code.iter().any(|l| l.contains("K3S_URL")) {
        return Ok(None);
    }
    Ok(Some(format!(
        "{} archetypes grant what mios-k3s requires ({}) and the unit runs `k3s server` with no K3S_URL -- each would stand up its OWN control plane",
        grantors.len(),
        join(grantors, ", ")
    )))
}

fn pacemaker_unfenced(_: &Value, root: &Path) -> Result<Option<String>, String> {
    let unfenced = Regex::new(r"stonith-enabled\s*=\s*false").map_err(|e| e.to_string())?;
    let mut hits = Vec::new();
    for base in ["usr/lib/systemd/system", "usr/libexec/mios"] {
        let dir = root.join(base);
        if !present(root, &dir)? {
            continue;
        }
        let mut files = std::fs::read_dir(&dir)
            .and_then(|entries| {
                entries
                    .map(|e| e.map(|e| e.path()))
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
        files.sort();
        for file in files.iter().filter(|f| f.is_file()) {
            let body =
                text_lossy(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            for (i, line) in lines(&body).iter().enumerate() {
                if !is_comment(line) && unfenced.is_match(line) {
                    hits.push(format!("{base}/{name}:{}", i + 1));
                }
            }
        }
    }
    Ok((!hits.is_empty()).then(|| {
        format!(
            "fencing is disabled ({}) -- safe on one node, and how split-brain corrupts data on more",
            hits.join(", ")
        )
    }))
}

fn fleet_safety(ctx: &Ctx) -> Check {
    fleet(&ctx.root).unwrap_or_else(Check::cannot_run)
}

fn fleet(root: &Path) -> Result<Check, String> {
    let data = ssot(root).map_err(|e| format!("cannot read {e}"))?;
    let Some(max_nodes) = integer(at(&data, "blades.max_nodes")) else {
        return Ok(Check::of(
            vec!["[blades].max_nodes is unset -- the fleet has no declared size, so nothing can tell a standalone-only config from a broken one".into()],
            "",
        ));
    };
    let Some(hazards) = at(&data, "blades.hazards") else {
        return Ok(Check::of(
            vec!["[blades.hazards] is absent -- nothing bounds how many above-one-node hazards the tree may carry".into()],
            "",
        ));
    };

    let mut findings = Vec::new();
    let register: Vec<String> = match hazards.get("accepted") {
        Some(Value::Array(ids)) => ids
            .iter()
            .map(|id| string(id).trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect(),
        Some(_) => return Err("[blades.hazards].accepted is not a list".into()),
        None => {
            findings.push("[blades.hazards] declares no `accepted` key -- an implied empty register is indistinguishable from a forgotten one".into());
            Vec::new()
        }
    };
    let accepted: BTreeSet<&str> = register.iter().map(String::as_str).collect();
    if accepted.len() != register.len() {
        let twice = accepted
            .iter()
            .filter(|id| register.iter().filter(|r| r == *id).count() > 1);
        findings.push(format!(
            "[blades.hazards].accepted lists a hazard twice: {}",
            join(twice, ", ")
        ));
    }
    if !register.is_sorted() {
        findings.push("[blades.hazards].accepted is not sorted -- an unsorted register hides an addition inside a reordering".into());
    }
    for id in &accepted {
        if !DETECTORS.iter().any(|(known, _)| known == id) {
            findings.push(format!(
                "[blades.hazards].accepted names '{id}', which no detector produces -- it can never be retired"
            ));
        }
    }

    let ceiling = integer(hazards.get("max_accepted"));
    let shown = |v: Option<&Value>| v.map_or_else(|| "None".to_owned(), string);
    let summary = format!(
        "fleet is {}-{} nodes (typical {}); {} above-one-node hazard(s) accepted (ceiling {}).",
        shown(at(&data, "blades.min_nodes")),
        shown(at(&data, "blades.max_nodes")),
        shown(at(&data, "blades.typical_nodes")),
        register.len(),
        ceiling.map_or_else(|| "None".to_owned(), |c| c.to_string())
    );
    // Standalone by declaration: the hazards cannot bite, and raising max_nodes re-arms them.
    if max_nodes <= 1 {
        return Ok(Check::of(findings, summary));
    }

    let mut retired = Vec::new();
    for (id, detect) in DETECTORS {
        match (detect(&data, root), accepted.contains(id)) {
            (Ok(Some(detail)), false) => findings.push(format!(
                "{id}: {detail}. Fix it, or accept it in [blades.hazards].accepted with a justification -- [blades].max_nodes is {max_nodes}"
            )),
            // A unit that is gone cannot reproduce its registered hazard either.
            (Ok(None) | Err(_), true) => retired.push(format!(
                "[blades.hazards].accepted carries '{id}', which no longer reproduces -- drop it; the register only shrinks"
            )),
            (Err(why), false) => return Err(why),
            (Ok(_), _) => {}
        }
    }
    findings.append(&mut retired);

    let held = register.len();
    match ceiling.map(|c| (c, (held as i64).cmp(&c))) {
        None => findings.push("[blades.hazards].max_accepted is unset -- without a ceiling the register absorbs new hazards as fast as they appear".into()),
        Some((c, Ordering::Greater)) => findings.push(format!(
            "[blades.hazards].accepted holds {held}, over the ratchet ceiling max_accepted = {c}. The ceiling only comes DOWN"
        )),
        Some((c, Ordering::Less)) => findings.push(format!(
            "[blades.hazards].accepted holds {held} but max_accepted is {c} -- lower it to {held} so the ground gained is held"
        )),
        Some((_, Ordering::Equal)) => {}
    }
    Ok(Check::of(findings, summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(check: fn(&Ctx) -> Check, files: &[(&str, &str)]) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        check(&Ctx {
            root: tmp.path().to_path_buf(),
            args: Vec::new(),
        })
    }

    const TOML: &str = super::super::support::SSOT;
    const K3S: &str = "usr/share/containers/systemd/mios-k3s.container";

    #[test]
    fn a_pool_of_distinct_movable_lanes_is_clean() {
        let check = run(
            node_pool,
            &[(
                TOML,
                r#"
dispatch.lane_priority = "gpu:8, cpu:7,_default:5"
blades.b1 = {}
[nodes]
a = { endpoint = "http://localhost:${PORT}/v1", model = "m", lane = "gpu", blade = "b1" }
b = { endpoint = "http://b1.mesh:8520/v1", model = "m", lane = "cpu" }
c = { endpoint = "", lane = "cpu" }
d = { lane = "cpu" }
"#,
            )],
        );
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(
            check.summary,
            "4 node(s) over 2 distinct endpoint(s); lanes cpu/gpu; 2 declared inert"
        );
    }

    #[test]
    fn every_dishonest_node_is_named() {
        let check = run(
            node_pool,
            &[(
                TOML,
                r#"
dispatch.lane_priority = "gpu:8,cpu:7"
[nodes]
a = { endpoint = "http://x/v1", model = "m", lane = "gpu" }
b = { endpoint = "http://x/v1/", model = "m", lane = "gpu" }
c = { endpoint = "http://x/v1", model = "n", lane = "quantum", blade = "b9" }
d = { endpoint = "http://127.0.0.1:8520/v1", lane = "cpu" }
"#,
            )],
        );
        assert_eq!(
            check.findings,
            [
                "[nodes].b duplicates [nodes].a exactly (http://x/v1) -- the fan-out counts one backend as two lanes",
                "endpoint http://x/v1 is declared as gpu/quantum by a, b, c -- one endpoint, one lane",
                "[nodes].c declares lane 'quantum', which [dispatch].lane_priority does not budget (legal: cpu, gpu)",
                "[nodes].c names blade 'b9', which [blades] does not declare",
                "[nodes].d bakes port 8520 into its endpoint -- an /etc/mios overlay cannot move it, so the node can never be offloaded",
            ]
        );
    }

    #[test]
    fn an_empty_pool_or_a_missing_ssot_is_not_clean() {
        let empty = run(node_pool, &[(TOML, "dispatch.lane_priority = 'gpu:8'")]);
        assert_eq!(
            empty.findings,
            ["[nodes] declares no compute node -- the gate would pass vacuously over an empty pool"]
        );
        assert!(run(node_pool, &[]).cannot_run.is_some());
        assert!(run(fleet_safety, &[]).cannot_run.is_some());
    }

    fn fleet_toml(max_nodes: i64, hazards: &str) -> String {
        format!(
            r#"
[blades]
min_nodes = 1
typical_nodes = 3
max_nodes = {max_nodes}
hazards = {{ {hazards} }}
[blade]
requires.mios-k3s = "controller"
archetypes = {{ a = ["controller", "x"], b = "controller", seat = [] }}
"#
        )
    }

    #[test]
    fn registered_hazards_are_silent_and_unregistered_ones_are_not() {
        let unit = (K3S, "[Container]\n# K3S_URL\nExec=server --x\n");
        let ha = (
            "usr/libexec/mios/ha",
            "# stonith-enabled=false\npcs stonith-enabled = false\n",
        );
        let both = "accepted = ['k3s-multi-server', 'pacemaker-unfenced'], max_accepted = 2";
        let check = run(fleet_safety, &[(TOML, &fleet_toml(6, both)), unit, ha]);
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(
            check.summary,
            "fleet is 1-6 nodes (typical 3); 2 above-one-node hazard(s) accepted (ceiling 2)."
        );

        let none = "accepted = [], max_accepted = 0";
        let check = run(fleet_safety, &[(TOML, &fleet_toml(6, none)), unit, ha]);
        assert_eq!(
            check.findings,
            [
                "k3s-multi-server: 2 archetypes grant what mios-k3s requires (a, b) and the unit runs `k3s server` with no K3S_URL -- each would stand up its OWN control plane. Fix it, or accept it in [blades.hazards].accepted with a justification -- [blades].max_nodes is 6",
                "pacemaker-unfenced: fencing is disabled (usr/libexec/mios/ha:2) -- safe on one node, and how split-brain corrupts data on more. Fix it, or accept it in [blades.hazards].accepted with a justification -- [blades].max_nodes is 6",
            ]
        );
        let standalone = run(fleet_safety, &[(TOML, &fleet_toml(1, none)), unit, ha]);
        assert_eq!(standalone.findings, [""; 0]);
    }

    #[test]
    fn a_k3s_unit_that_is_not_there_is_not_clean() {
        let none = "accepted = [], max_accepted = 0";
        let check = run(fleet_safety, &[(TOML, &fleet_toml(6, none))]);
        assert!(check.cannot_run.unwrap().contains(K3S));
    }

    #[test]
    fn the_fleet_and_its_register_must_be_declared() {
        let one = "max_nodes = 6, hazards = { accepted = ['k3s-multi-server']";
        for (blades, unit, expected) in [
            ("min_nodes = 1", "", "[blades].max_nodes is unset"),
            ("max_nodes = 6", "", "[blades.hazards] is absent"),
            (
                "max_nodes = 6, hazards = { max_accepted = 0 }",
                "",
                "[blades.hazards] declares no `accepted` key",
            ),
            (
                &format!("{one} }}"),
                "Exec=server",
                "[blades.hazards].max_accepted is unset",
            ),
            (
                &format!("{one}, max_accepted = 9 }}"),
                "Exec=server",
                "[blades.hazards].accepted holds 1 but max_accepted is 9 -- lower it to 1 ",
            ),
            (
                &format!("{one}, max_accepted = 1 }}"),
                "Environment=K3S_URL=x\nExec=server",
                "[blades.hazards].accepted carries 'k3s-multi-server', which no longer",
            ),
        ] {
            let toml = format!(
                "blades = {{ {blades} }}\nblade = {{ requires.mios-k3s = 'c', archetypes = {{ a = 'c', b = 'c' }} }}"
            );
            let check = run(fleet_safety, &[(TOML, &toml), (K3S, unit)]);
            assert_eq!(check.findings.len(), 1, "{blades}: {check:?}");
            assert!(check.findings[0].starts_with(expected), "{check:?}");
        }
    }

    #[test]
    fn a_malformed_declaration_is_not_clean() {
        for lanes in ["[]", "0.0", "{}"] {
            let toml = format!("dispatch.lane_priority = {lanes}\nnodes.a.endpoint = 'x'");
            assert_eq!(
                run(node_pool, &[(TOML, &toml)]).findings,
                ["[dispatch].lane_priority declares no lanes -- the gate would pass vacuously"]
            );
        }
        let blades = "blades = { max_nodes = 6, hazards = { accepted = [], max_accepted = 0 } }\n";
        for blade in [
            "blade = 'x'",
            "blade.requires = 'x'",
            "blade.archetypes = ['x']",
            "blade.requires.mios-k3s = 5",
            "blade = { requires.mios-k3s = 'c', archetypes.a = 5 }",
        ] {
            let check = run(fleet_safety, &[(TOML, &format!("{blades}{blade}"))]);
            assert!(check.cannot_run.is_some(), "{blade}");
        }
        let keyed = "blade = { requires.mios-k3s = 'c', archetypes = { a = { c = 1 }, b = 'c' } }";
        let files = [(TOML, &*format!("{blades}{keyed}")), (K3S, "Exec=server\n")];
        assert_eq!(run(fleet_safety, &files).findings.len(), 1);
    }

    #[test]
    fn the_register_only_shrinks() {
        let hazards = "accepted = ['pacemaker-unfenced', 'ghost', 'ghost'], max_accepted = 2";
        let unit = (K3S, "[Container]\n#Exec=server\n");
        let check = run(fleet_safety, &[(TOML, &fleet_toml(6, hazards)), unit]);
        assert_eq!(
            check.findings,
            [
                "[blades.hazards].accepted lists a hazard twice: ghost",
                "[blades.hazards].accepted is not sorted -- an unsorted register hides an addition inside a reordering",
                "[blades.hazards].accepted names 'ghost', which no detector produces -- it can never be retired",
                "[blades.hazards].accepted carries 'pacemaker-unfenced', which no longer reproduces -- drop it; the register only shrinks",
                "[blades.hazards].accepted holds 3, over the ratchet ceiling max_accepted = 2. The ceiling only comes DOWN",
            ]
        );
    }
}
