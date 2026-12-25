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

/// The planted trees and the row runner the four SSOT declaration modules share.
#[cfg(test)]
pub(super) mod fixture {
    use super::super::support::{ssot, Check, Ctx, SSOT};
    use std::fmt::Debug;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// As a file's body: a directory of that name.
    pub const DIR: &str = "\0dir";
    /// As a file's body: tracked, or for `.git` the whole repository, then removed.
    pub const GONE: &str = "\0gone";
    /// The outcome wanted of a clean check whose summary does not matter.
    pub const CLEAN: &[&str] = &[];

    /// A repository tracking `files`, of which a later one replaces an earlier one.
    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (rel, body) in files {
            let path = root.join(rel);
            if *body == DIR {
                fs::create_dir_all(path).unwrap();
            } else if *body != GONE || (*rel != ".git" && !path.exists()) {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, body).unwrap();
            }
        }
        for args in [&["init", "-q"][..], &["add", "-A"]] {
            let git = Command::new("git").arg("-C").arg(root).args(args).status();
            assert!(git.unwrap().success());
        }
        for (rel, _) in files.iter().filter(|(_, body)| *body == GONE) {
            let path = root.join(rel);
            if path.is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }
        tmp
    }

    /// The findings, or why the check could not run, or its summary when it is clean.
    fn outcome(check: Check, root: &Path) -> Vec<String> {
        let root = root.to_string_lossy();
        if let Some(why) = check.cannot_run {
            return vec![format!("cannot run: {}", why.replace(&*root, "<root>"))];
        }
        if check.findings.is_empty() {
            return vec![format!("clean: {}", check.summary)];
        }
        let found = check.findings.iter();
        found.map(|f| f.replace(&*root, "<root>")).collect()
    }

    /// The rows of one table that did not come out as wanted.
    #[derive(Default)]
    pub struct Table(Vec<String>);

    impl Table {
        /// Runs `check` over `toml` and `files`. A wanted line ending in `*` is a prefix.
        pub fn row<S: AsRef<str> + Debug>(
            &mut self,
            case: &str,
            check: fn(&Ctx) -> Check,
            toml: &str,
            files: &[(&str, &str)],
            want: &[S],
        ) {
            let tmp = tree(&[&[(SSOT, toml)], files].concat());
            let args = Vec::new();
            let root = tmp.path().to_path_buf();
            let got = outcome(check(&Ctx { root, args }), tmp.path());
            let agrees = |(got, want): (&String, &S)| match want.as_ref().strip_suffix('*') {
                Some(prefix) => got.starts_with(prefix),
                None => got == want.as_ref(),
            };
            let same = if want.is_empty() {
                got[0].starts_with("clean: ")
            } else {
                got.len() == want.len() && got.iter().zip(want).all(agrees)
            };
            if !same {
                let row = format!("{case}\n   got {got:#?}\n  want {want:#?}");
                self.0.push(row);
            }
        }

        pub fn same<T: PartialEq + Debug>(&mut self, case: &str, got: T, want: T) {
            if got != want {
                self.0
                    .push(format!("{case}\n   got {got:?}\n  want {want:?}"));
            }
        }

        pub fn finish(self) {
            let (count, rows) = (self.0.len(), self.0.join("\n"));
            assert!(count == 0, "{count} row(s) failed:\n{rows}");
        }
    }

    /// This checkout and its SSOT.
    pub fn shipped() -> (PathBuf, toml::Value) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let data = ssot(&root).unwrap();
        (root, data)
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{shipped, Table, CLEAN, DIR, GONE};
    use super::*;

    const K3S: &str = "usr/share/containers/systemd/mios-k3s.container";
    const SERVER: (&str, &str) = (K3S, "[Container]\n# K3S_URL\nExec=server --x\n");
    const HA: &str = "usr/libexec/mios/ha";
    const UNFENCED: (&str, &str) = (HA, "# stonith-enabled=false\npcs stonith-enabled = false\n");

    #[test]
    fn node_pool_rows() {
        let mut table = Table::default();
        let mut pool = |case: &str, nodes: &str, want: &[&str]| {
            let toml = format!(
                "dispatch.lane_priority = 'gpu:8, cpu:7,_default:5'\nblades.b1 = {{}}\n[nodes]\n{nodes}"
            );
            table.row(case, node_pool, &toml, &[], want);
        };
        pool(
            "distinct, movable, remote and inert nodes",
            r#"
a = { endpoint = "http://localhost:${PORT}/v1", model = "m", lane = "gpu", blade = "b1" }
b = { endpoint = "http://b1.mesh:8520/v1", model = "m", lane = "cpu" }
c = { endpoint = "", model = "i", lane = "cpu" }
d = { endpoint = "", model = "i", lane = "cpu" }
e = { endpoint = "http://localhost:${PORT}/v1", model = "n", lane = "gpu" }
f = { lane = "cpu" }
"#,
            &["clean: 6 node(s) over 2 distinct endpoint(s); lanes cpu/gpu; 3 declared inert"],
        );
        pool(
            "every kind of dishonest node",
            r#"
a = { endpoint = "http://x/v1", model = "m", lane = "gpu" }
b = { endpoint = "http://x/v1/", model = "m", lane = "gpu" }
c = { endpoint = "http://x/v1", model = "n", lane = "quantum", blade = "b9" }
d = { endpoint = "http://127.0.0.1:8520/v1", lane = "cpu" }
e = { endpoint = "http://localhost:8521/v1", lane = "cpu" }
"#,
            &[
                "[nodes].b duplicates [nodes].a exactly (http://x/v1) -- the fan-out counts one backend as two lanes",
                "endpoint http://x/v1 is declared as gpu/quantum by a, b, c -- one endpoint, one lane",
                "[nodes].c declares lane 'quantum', which [dispatch].lane_priority does not budget (legal: cpu, gpu)",
                "[nodes].c names blade 'b9', which [blades] does not declare",
                "[nodes].d bakes port 8520 into its endpoint -- an /etc/mios overlay cannot move it, so the node can never be offloaded",
                "[nodes].e bakes port 8521 into its endpoint -- an /etc/mios overlay cannot move it, so the node can never be offloaded",
            ],
        );
        pool(
            "one endpoint in two budgeted lanes",
            "a = { endpoint = 'x', model = 'm', lane = 'gpu' }\nb = { endpoint = 'x', model = 'n', lane = 'cpu' }",
            &["endpoint x is declared as cpu/gpu by a, b -- one endpoint, one lane"],
        );
        let empty =
            "[nodes] declares no compute node -- the gate would pass vacuously over an empty pool";
        pool("an empty pool", "", &[empty]);

        let mut raw = |case: &str, toml: &str, want: &str| {
            table.row(case, node_pool, toml, &[], &[want]);
        };
        raw("no pool", "dispatch.lane_priority = 'gpu:8'", empty);
        raw(
            "a blade named where none are declared",
            "dispatch.lane_priority = 'gpu:8'\nnodes.a = { endpoint = 'x', blade = 'b9' }",
            "[nodes].a names blade 'b9', which [blades] does not declare",
        );
        for lanes in ["''", "'_default:5'", "[]", "0.0", "{}"] {
            raw(
                &format!("lane_priority = {lanes}"),
                &format!("dispatch.lane_priority = {lanes}\nnodes.a.endpoint = 'x'"),
                "[dispatch].lane_priority declares no lanes -- the gate would pass vacuously",
            );
        }
        raw(
            "no SSOT",
            GONE,
            "cannot run: cannot read <root>/usr/share/mios/mios.toml: No such file or directory (os error 2)",
        );
        table.finish();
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

    /// The finding for a hazard that reproduces and is not registered.
    fn unregistered(hazard: &str, max_nodes: i64) -> String {
        format!("{hazard}. Fix it, or accept it in [blades.hazards].accepted with a justification -- [blades].max_nodes is {max_nodes}")
    }

    fn multi_server(count: usize, grantors: &str) -> String {
        format!("k3s-multi-server: {count} archetypes grant what mios-k3s requires ({grantors}) and the unit runs `k3s server` with no K3S_URL -- each would stand up its OWN control plane")
    }

    fn no_fencing(at: &str) -> String {
        format!("pacemaker-unfenced: fencing is disabled ({at}) -- safe on one node, and how split-brain corrupts data on more")
    }

    #[test]
    fn fleet_safety_rows() {
        let mut table = Table::default();
        let none = "accepted = [], max_accepted = 0";
        let both = "accepted = ['k3s-multi-server', 'pacemaker-unfenced'], max_accepted = 2";
        let retired = |id: &str| {
            format!("[blades.hazards].accepted carries '{id}', which no longer reproduces -- drop it; the register only shrinks")
        };
        let k3s = unregistered(&multi_server(2, "a, b"), 6);
        let gone =
            format!("cannot run: cannot read <root>/{K3S}: No such file or directory (os error 2)");

        let mut fleet = |case: &str, max, hazards: &str, files: &[(&str, &str)], want: &[&str]| {
            table.row(case, fleet_safety, &fleet_toml(max, hazards), files, want);
        };
        fleet(
            "both hazards registered",
            6,
            both,
            &[SERVER, UNFENCED],
            &["clean: fleet is 1-6 nodes (typical 3); 2 above-one-node hazard(s) accepted (ceiling 2)."],
        );
        fleet(
            "both hazards unregistered",
            6,
            none,
            &[SERVER, UNFENCED],
            &[&k3s, &unregistered(&no_fencing(&format!("{HA}:2")), 6)],
        );
        fleet(
            "standalone by declaration",
            1,
            none,
            &[SERVER, UNFENCED],
            CLEAN,
        );
        fleet(
            "two nodes re-arm the hazard",
            2,
            none,
            &[SERVER],
            &[&unregistered(&multi_server(2, "a, b"), 2)],
        );
        for (case, body) in [
            (
                "a server commented out",
                "[Container]\n#Exec=server\nExec=/bin/true\n",
            ),
            ("a join path", "Environment=K3S_URL=x\nExec=server\n"),
            ("an agent that joins", "Environment=K3S_URL=x\nExec=agent\n"),
        ] {
            fleet(case, 6, none, &[(K3S, body)], CLEAN);
        }
        fleet(
            "fencing off in a unit",
            6,
            none,
            &[
                (K3S, ""),
                (
                    "usr/lib/systemd/system/ha.service",
                    "ExecStart=pcs property set stonith-enabled=false\n",
                ),
            ],
            &[&unregistered(
                &no_fencing("usr/lib/systemd/system/ha.service:1"),
                6,
            )],
        );
        fleet(
            "fencing only in a comment",
            6,
            none,
            &[(K3S, ""), (HA, " # stonith-enabled=false\ntrue\n")],
            CLEAN,
        );
        fleet(
            "an unregistered k3s unit that is not there",
            6,
            none,
            &[],
            &[&gone],
        );
        fleet(
            "a registered k3s unit that is not there",
            6,
            "accepted = ['k3s-multi-server'], max_accepted = 1",
            &[],
            &[&retired("k3s-multi-server")],
        );
        fleet(
            "a tracked program directory that is gone",
            6,
            none,
            &[(K3S, ""), UNFENCED, ("usr/libexec/mios", GONE)],
            &["cannot run: usr/libexec/mios is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"],
        );
        fleet(
            "a k3s unit that cannot be read",
            6,
            none,
            &[(K3S, DIR)],
            &[&format!(
                "cannot run: cannot read <root>/{K3S}: Is a directory (os error 21)"
            )],
        );
        fleet(
            "an unsorted, repeated, unknown and overfull register",
            6,
            "accepted = ['pacemaker-unfenced', 'ghost', 'ghost'], max_accepted = 2",
            &[(K3S, "")],
            &[
                "[blades.hazards].accepted lists a hazard twice: ghost",
                "[blades.hazards].accepted is not sorted -- an unsorted register hides an addition inside a reordering",
                "[blades.hazards].accepted names 'ghost', which no detector produces -- it can never be retired",
                &retired("pacemaker-unfenced"),
                "[blades.hazards].accepted holds 3, over the ratchet ceiling max_accepted = 2. The ceiling only comes DOWN",
            ],
        );

        let one = "max_nodes = 6, hazards = { accepted = ['k3s-multi-server']";
        for (case, blades, unit, want) in [
            (
                "no fleet size",
                "min_nodes = 1",
                "",
                "[blades].max_nodes is unset -- the fleet has no declared size, so nothing can tell a standalone-only config from a broken one",
            ),
            (
                "no hazard table",
                "max_nodes = 6",
                "",
                "[blades.hazards] is absent -- nothing bounds how many above-one-node hazards the tree may carry",
            ),
            (
                "no register",
                "max_nodes = 6, hazards = { max_accepted = 0 }",
                "",
                "[blades.hazards] declares no `accepted` key -- an implied empty register is indistinguishable from a forgotten one",
            ),
            (
                "a register that is no list",
                "max_nodes = 6, hazards = { accepted = 'x' }",
                "",
                "cannot run: [blades.hazards].accepted is not a list",
            ),
            (
                "no ceiling",
                &format!("{one} }}"),
                "Exec=server",
                "[blades.hazards].max_accepted is unset -- without a ceiling the register absorbs new hazards as fast as they appear",
            ),
            (
                "a ceiling below the register",
                &format!("{one}, max_accepted = 0 }}"),
                "Exec=server",
                "[blades.hazards].accepted holds 1, over the ratchet ceiling max_accepted = 0. The ceiling only comes DOWN",
            ),
            (
                "a ceiling left high",
                &format!("{one}, max_accepted = 9 }}"),
                "Exec=server",
                "[blades.hazards].accepted holds 1 but max_accepted is 9 -- lower it to 1 so the ground gained is held",
            ),
            (
                "a registered hazard with a join path",
                &format!("{one}, max_accepted = 1 }}"),
                "Environment=K3S_URL=x\nExec=server",
                &retired("k3s-multi-server"),
            ),
        ] {
            let toml = format!(
                "blades = {{ {blades} }}\nblade = {{ requires.mios-k3s = 'c', archetypes = {{ a = 'c', b = 'c' }} }}"
            );
            table.row(case, fleet_safety, &toml, &[(K3S, unit)], &[want]);
        }

        let no_list = "cannot run: 5 is not a list of capabilities";
        let three = unregistered(&multi_server(3, "a, b, c"), 6);
        for (blade, want) in [
            ("blade = 'x'", "cannot run: [blade] is not a table"),
            (
                "blade.requires = 'x'",
                "cannot run: [blade.requires] is not a table",
            ),
            (
                "blade.archetypes = ['x']",
                "cannot run: [blade.archetypes] is not a table",
            ),
            ("blade.requires.mios-k3s = 5", no_list),
            (
                "blade = { requires.mios-k3s = 'c', archetypes.a = 5 }",
                no_list,
            ),
            (
                "blade = { requires.mios-k3s = 'c', archetypes = { a = { c = 1 }, b = 'c' } }",
                &k3s,
            ),
            (
                "blade = { requires.mios-k3s = ['c'], archetypes = { a = 'c', b = 'c', c = 'c' } }",
                &three,
            ),
            (
                "blade = { requires.mios-k3s = 'c', archetypes = { a = 'c', b = 'x' } }",
                "",
            ),
            (
                "blade = { requires.mios-k3s = [], archetypes = { a = 'c', b = 'c' } }",
                "",
            ),
            ("blade.archetypes = { a = 'c', b = 'c' }", ""),
        ] {
            let toml = format!("blades = {{ max_nodes = 6, hazards = {{ {none} }} }}\n{blade}");
            let want = if want.is_empty() { CLEAN } else { &[want] };
            table.row(blade, fleet_safety, &toml, &[SERVER], want);
        }
        table.row(
            "no SSOT",
            fleet_safety,
            GONE,
            &[],
            &["cannot run: cannot read <root>/usr/share/mios/mios.toml: No such file or directory (os error 2)"],
        );
        table.finish();
    }

    #[test]
    fn shipped_declarations() {
        let (_, data) = shipped();
        let mut table = Table::default();
        let nodes = nodes(&data);
        table.same("a cpu lane", nodes.iter().any(|n| n.lane == "cpu"), true);
        let live = nodes.iter().map(|n| &n.endpoint).filter(|e| !e.is_empty());
        let distinct: BTreeSet<_> = live.clone().collect();
        table.same("one node per endpoint", distinct.len(), live.count());
        for (key, want) in [("min_nodes", 1), ("typical_nodes", 3), ("max_nodes", 6)] {
            table.same(
                key,
                integer(at(&data, &format!("blades.{key}"))),
                Some(want),
            );
        }
        table.finish();
    }
}
