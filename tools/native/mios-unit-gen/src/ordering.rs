// AI-hint: Start-order graph check for [units.*]: fails on After/Before cycles and self-dependencies, warns on Requires without After, emits the topological order.
//! Ordering validation. systemd breaks an ordering cycle by deleting a job at
//! boot, arbitrarily; this fails generation first and prints the cycle path.
//!
//! Ordering edge `A -> B` means "A starts before B": `After=A` on B, `Before=B`
//! on A. `Requires=/Wants=/BindsTo=` do not order by themselves; they feed the
//! "Requires without After" race warning. A Quadlet `Pod=x.pod` implies
//! `Requires=` and `After=` on `x-pod.service`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const DEP_KEYS: [&str; 5] = ["Requires", "Wants", "BindsTo", "Requisite", "PartOf"];

#[derive(Debug, Default)]
pub struct OrderingReport {
    /// Cycles as unit paths, first unit repeated at the end.
    pub cycles: Vec<Vec<String>>,
    /// Units that name themselves in After/Before/Requires/Wants/BindsTo/...
    pub self_deps: Vec<(String, String)>,
    /// (unit, required) pairs with Requires/BindsTo but no ordering either way.
    pub races: Vec<(String, String)>,
    /// Start order (acyclic part), deterministic.
    pub order: Vec<String>,
}

impl OrderingReport {
    pub fn failed(&self) -> bool {
        !self.cycles.is_empty() || !self.self_deps.is_empty()
    }
    pub fn errors(&self) -> Vec<String> {
        let mut e: Vec<String> = self
            .self_deps
            .iter()
            .map(|(u, k)| format!("{u}: {k}= names the unit itself"))
            .collect();
        e.extend(
            self.cycles
                .iter()
                .map(|c| format!("ordering cycle: {}", c.join(" -> "))),
        );
        e
    }
}

#[derive(Default)]
struct Graph {
    before: BTreeMap<String, BTreeSet<String>>, // a -> units that start after a
    requires: BTreeSet<(String, String)>,
    self_deps: BTreeSet<(String, String)>,
}

impl Graph {
    fn node(&mut self, n: &str) {
        self.before.entry(n.to_string()).or_default();
    }
    fn add(&mut self, unit: &str, key: &str, targets: &str) {
        self.node(unit);
        for t in targets.split_whitespace() {
            self.node(t);
            if t == unit {
                self.self_deps.insert((unit.to_string(), key.to_string()));
                continue;
            }
            match key {
                "After" => {
                    self.before
                        .entry(t.to_string())
                        .or_default()
                        .insert(unit.to_string());
                }
                "Before" => {
                    self.before
                        .entry(unit.to_string())
                        .or_default()
                        .insert(t.to_string());
                }
                "Requires" | "BindsTo" => {
                    self.requires.insert((unit.to_string(), t.to_string()));
                }
                _ => {}
            }
        }
    }
}

/// `x.service.d/10-a.conf` -> `x.service`.
fn base_unit(name: &str) -> &str {
    name.split_once(".d/").map_or(name, |(b, _)| b)
}

fn value_text(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        toml::Value::Array(a) => a
            .iter()
            .filter_map(|i| i.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn add_ssot_units(g: &mut Graph, doc: &toml::Value, table: &str) {
    let Some(units) = doc.get(table).and_then(|u| u.as_table()) else {
        return;
    };
    for (name, val) in units {
        let unit = base_unit(name);
        let Some(section) = val.get("Unit").and_then(|s| s.as_table()) else {
            continue;
        };
        g.node(unit);
        for (k, v) in section {
            let key = super::directive_name(k);
            if key == "After" || key == "Before" || DEP_KEYS.contains(&key) {
                g.add(unit, key, &value_text(v));
            }
        }
    }
}

/// Quadlet `*.container` / `*.pod` files: their [Unit] edges plus `Pod=`.
fn add_quadlets(g: &mut Graph, dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    files.sort();
    for p in files {
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let unit = match ext {
            "container" => format!("{stem}.service"),
            "pod" => format!("{stem}-pod.service"),
            _ => continue,
        };
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        g.node(&unit);
        let mut section = String::new();
        for line in text.lines().map(str::trim) {
            if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = s.to_string();
            } else if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim());
                if section == "Unit" && (k == "After" || k == "Before" || DEP_KEYS.contains(&k)) {
                    g.add(&unit, k, v);
                } else if section == "Container" && k == "Pod" {
                    if let Some(pod) = v.strip_suffix(".pod") {
                        let ps = format!("{pod}-pod.service");
                        g.add(&unit, "Requires", &ps);
                        g.add(&unit, "After", &ps);
                    }
                }
            }
        }
    }
}

fn analyse(g: Graph) -> OrderingReport {
    let mut report = OrderingReport {
        self_deps: g.self_deps.iter().cloned().collect(),
        ..Default::default()
    };
    // Race: Requires without After on this side or Before on the other.
    for (a, b) in &g.requires {
        let ordered = g.before.get(b).is_some_and(|s| s.contains(a))
            || g.before.get(a).is_some_and(|s| s.contains(b));
        if !ordered {
            report.races.push((a.clone(), b.clone()));
        }
    }
    // Cycles: DFS with an explicit path; one cycle reported per back edge.
    let mut state: BTreeMap<&str, u8> = BTreeMap::new(); // 1 = on path, 2 = done
    fn dfs<'a>(
        n: &'a str,
        g: &'a BTreeMap<String, BTreeSet<String>>,
        state: &mut BTreeMap<&'a str, u8>,
        path: &mut Vec<&'a str>,
        out: &mut Vec<Vec<String>>,
    ) {
        state.insert(n, 1);
        path.push(n);
        for m in &g[n] {
            match state.get(m.as_str()) {
                Some(1) => {
                    let i = path.iter().position(|p| *p == m).unwrap_or(0);
                    let mut c: Vec<String> = path[i..].iter().map(|s| s.to_string()).collect();
                    c.push(m.clone());
                    out.push(c);
                }
                Some(_) => {}
                None => dfs(m, g, state, path, out),
            }
        }
        path.pop();
        state.insert(n, 2);
    }
    for n in g.before.keys() {
        if !state.contains_key(n.as_str()) {
            dfs(
                n,
                &g.before,
                &mut state,
                &mut Vec::new(),
                &mut report.cycles,
            );
        }
    }
    // Kahn, smallest name first.
    let mut indeg: BTreeMap<&str, usize> = g.before.keys().map(|k| (k.as_str(), 0)).collect();
    for ms in g.before.values() {
        for m in ms {
            *indeg.entry(m.as_str()).or_insert(0) += 1;
        }
    }
    let mut ready: BTreeSet<&str> = indeg
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(k, _)| *k)
        .collect();
    while let Some(n) = ready.pop_first() {
        report.order.push(n.to_string());
        for m in &g.before[n] {
            let d = indeg.entry(m.as_str()).or_insert(1);
            *d -= 1;
            if *d == 0 {
                ready.insert(m.as_str());
            }
        }
    }
    report
}

/// Check `[units.*]` and `[user_units.*]` of an SSOT document, plus Quadlet
/// files in `quadlet_dir` when given. Each table is its own graph, so a system
/// unit and a user unit of the same name never alias.
pub fn check_ordering(
    ssot_toml: &str,
    quadlet_dir: Option<&Path>,
) -> Result<OrderingReport, toml::de::Error> {
    let doc: toml::Value = toml::from_str(ssot_toml)?;
    let mut g = Graph::default();
    add_ssot_units(&mut g, &doc, "units");
    if let Some(d) = quadlet_dir {
        add_quadlets(&mut g, d);
    }
    let mut report = analyse(g);
    let mut u = Graph::default();
    add_ssot_units(&mut u, &doc, "user_units");
    let ur = analyse(u);
    report.cycles.extend(ur.cycles);
    report.self_deps.extend(ur.self_deps);
    report.races.extend(ur.races);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toml_of(units: &[(&str, &str)]) -> String {
        units
            .iter()
            .map(|(n, u)| format!("[units.\"{n}\".Unit]\n{u}\n"))
            .collect()
    }

    #[test]
    fn cycle_prints_path() {
        let t = toml_of(&[
            ("a.service", "After = \"b.service\""),
            ("b.service", "After = [\"c.service\"]"),
            ("c.service", "Before = \"b.service\"\nAfter = \"a.service\""),
        ]);
        let r = check_ordering(&t, None).unwrap();
        assert!(r.failed());
        assert!(r.errors()[0].contains(" -> "), "{:?}", r.errors());
    }

    #[test]
    fn self_dependency_and_race() {
        let t = toml_of(&[
            ("a.service", "Requires = \"a.service b.service\""),
            ("b.service", ""),
        ]);
        let r = check_ordering(&t, None).unwrap();
        assert_eq!(r.self_deps.len(), 1);
        assert_eq!(r.races, vec![("a.service".into(), "b.service".into())]);
    }

    #[test]
    fn acyclic_orders() {
        let t = toml_of(&[(
            "a.service",
            "After = \"b.service\"\nRequires = \"b.service\"",
        )]);
        let r = check_ordering(&t, None).unwrap();
        assert!(!r.failed() && r.races.is_empty());
        assert_eq!(r.order, vec!["b.service", "a.service"]);
    }
}
